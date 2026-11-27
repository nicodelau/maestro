use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use maestro_core::{
    approval_id, now_ms, AgentKind, BudgetParts, ControlQueue, ErrorCode, Event, EventEnvelope,
    EventSink, ExecutionResult, IdempotencyLedger, IdempotencyState, JobId, JobStatus, Notifier,
    NotifyEvent, NotifyKind, Outcome, Profile, ProfileGuard, ProjectConfig, RepoMount,
    ResumeRequest, RoleBackend, RoleRequest, StepBudget, StepId, StepStatus, TokenUsage,
};
use maestro_supervisor::Executor;
use tokio_util::sync::CancellationToken;

use crate::exec::approval::{
    check_cancel_control, emit_job_status, emit_step_status, format_permission_approval_for_repos,
    is_agy_command_denial, send_notification, wait_for_approval, ApprovalOutcome,
    WaitApprovalParams, CONTROL_POLL_INTERVAL,
};
use crate::exec::artifacts::{
    ensure_job_dir, validate_json_output, write_artifact, write_checkpoint, Checkpoint,
    WriteArtifactParams, RUN_STDOUT_MAX_BYTES,
};
use crate::exec::context::{build_context_bundle, role_slug, ContextRequest, ITEM_MAX_BYTES};
use crate::exec::preflight::RunPlan;
use crate::exec::retry::{is_non_retryable_result, should_retry_on_fail};
use crate::exec::scope_guard::{capture_scope_snapshot, verify_scope_snapshot};
use crate::exec::shell::{build_segment_spec, ParsedCommandSegment};
use crate::exec::when_eval::{eval_when_with_inputs, StepEvalRecord};
use crate::model::{ApprovalShow, BudgetSpec, ForEachRepo, NotifyMode, Step, StepKind};

const MAX_LOG_LINES_PER_STEP: usize = 200;
const TERMINATE_GRACE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobRepo {
    pub name: String,
    pub path: PathBuf,
    pub check: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct JobEnv {
    pub profile: Profile,
    pub project: ProjectConfig,
    pub repo_root: PathBuf,
    pub job: JobId,
    pub guard: ProfileGuard,
    pub ticket: Option<String>,
    pub cwd_repo: Option<String>,
    pub job_repos: Vec<JobRepo>,
    pub repo_mounts: Vec<RepoMount>,
    pub locked_other_repos: HashSet<PathBuf>,
}

pub struct JobDeps {
    pub sink: Arc<dyn EventSink>,
    pub shell: Arc<dyn Executor>,
    pub roles: Arc<dyn RoleBackend>,
    pub controls: Arc<dyn ControlQueue>,
    pub idempotency: Arc<dyn IdempotencyLedger>,
    pub notifier: Arc<dyn Notifier>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobReport {
    pub status: JobStatus,
    pub failed_step: Option<StepId>,
    pub code: Option<ErrorCode>,
    pub usage: TokenUsage,
}

struct ExecCtx<'a> {
    plan: &'a RunPlan,
    env: &'a JobEnv,
    deps: &'a JobDeps,
    job_dir: PathBuf,
    job_repos: Vec<JobRepo>,
    repo_mounts: Vec<RepoMount>,
    cwd_repo: Option<String>,
    vars: BTreeMap<String, String>,
    prior_outputs: HashSet<String>,
    expanded_outputs: BTreeMap<String, Vec<String>>,
    eval_records: BTreeMap<StepId, StepEvalRecord>,
    step_attempts: HashMap<StepId, u32>,
    recorded_sessions: HashMap<(StepId, AgentKind), String>,
    retries_used: HashMap<StepId, u32>,
    last_run_failure: Option<String>,
    approval_seq: u32,
    total_usage: TokenUsage,
    job_status: JobStatus,
}

enum StepOutcome {
    Done,
    Skipped,
    Failed {
        code: ErrorCode,
        from_waiting_approval: bool,
        no_retry: bool,
    },
    Cancelled {
        from_waiting_approval: bool,
    },
}

pub async fn run_job(
    plan: RunPlan,
    env: JobEnv,
    deps: JobDeps,
    cancel: CancellationToken,
) -> JobReport {
    let job_dir = match ensure_job_dir(&env.repo_root, &env.job) {
        Ok(dir) => dir,
        Err(err) => {
            return JobReport {
                status: JobStatus::Blocked,
                failed_step: None,
                code: Some(err.code),
                usage: TokenUsage::default(),
            };
        }
    };

    let job_repos = if env.job_repos.is_empty() {
        let primary = env.project.primary_repo();
        vec![JobRepo {
            name: primary.name,
            path: env.repo_root.clone(),
            check: primary.check.or_else(|| plan.legacy_check_argv.clone()),
        }]
    } else {
        let mut repos = env.job_repos.clone();
        if repos.len() == 1 && repos[0].check.is_none() && plan.legacy_check_argv.is_some() {
            repos[0].check = plan.legacy_check_argv.clone();
        }
        repos
    };

    let repo_mounts = if env.repo_mounts.is_empty() {
        job_repos
            .iter()
            .map(|r| RepoMount {
                name: r.name.clone(),
                path: r.path.clone(),
                in_job: true,
            })
            .collect()
    } else {
        env.repo_mounts.clone()
    };

    let cwd_repo = env
        .cwd_repo
        .clone()
        .or_else(|| job_repos.first().map(|r| r.name.clone()));

    let any_repo_has_check = job_repos
        .iter()
        .any(|r| r.check.as_ref().is_some_and(|argv| !argv.is_empty()));

    let mut vars = plan.resolved_inputs.clone();
    vars.insert("job".to_owned(), env.job.as_str().to_owned());
    vars.insert("profile".to_owned(), env.profile.as_str().to_owned());
    vars.insert("project".to_owned(), env.project.id.as_str().to_owned());
    vars.insert(
        "job.has_check".to_owned(),
        if any_repo_has_check { "true" } else { "false" }.to_owned(),
    );

    if let Err(err) = deps.sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile: env.profile,
        project: env.project.id.clone(),
        job: Some(env.job.clone()),
        step: None,
        event: Event::JobCreated {
            workflow: plan.workflow.name.clone(),
            ticket: env.ticket.clone(),
            repos: job_repos.iter().map(|r| r.name.clone()).collect(),
            cwd_repo: cwd_repo.clone(),
        },
    }) {
        return JobReport {
            status: JobStatus::Blocked,
            failed_step: None,
            code: Some(err.code),
            usage: TokenUsage::default(),
        };
    }

    if let Err(err) = emit_job_status(
        &*deps.sink,
        env.profile,
        &env.project.id,
        &env.job,
        JobStatus::Queued,
        JobStatus::Running,
    ) {
        return JobReport {
            status: JobStatus::Blocked,
            failed_step: None,
            code: Some(err.code),
            usage: TokenUsage::default(),
        };
    }

    let mut ctx = ExecCtx {
        plan: &plan,
        env: &env,
        deps: &deps,
        job_dir,
        job_repos,
        repo_mounts,
        cwd_repo,
        vars,
        prior_outputs: HashSet::new(),
        expanded_outputs: BTreeMap::new(),
        eval_records: BTreeMap::new(),
        step_attempts: HashMap::new(),
        recorded_sessions: HashMap::new(),
        retries_used: HashMap::new(),
        last_run_failure: None,
        approval_seq: 0,
        total_usage: TokenUsage::default(),
        job_status: JobStatus::Running,
    };

    for (idx, step) in plan.workflow.steps.iter().enumerate() {
        if is_cancelled(&deps, &env.job, &cancel) {
            return finish_cancelled(&mut ctx, None, false);
        }

        let outcome = execute_step_with_retry(&mut ctx, idx, &cancel).await;
        match outcome {
            StepOutcome::Done | StepOutcome::Skipped => {}
            StepOutcome::Cancelled {
                from_waiting_approval,
            } => {
                return finish_cancelled(&mut ctx, Some(&step.id), from_waiting_approval);
            }
            StepOutcome::Failed {
                code,
                from_waiting_approval,
                ..
            } => {
                return finish_blocked(&mut ctx, Some(&step.id), code, from_waiting_approval);
            }
        }
    }

    if let Err(err) = emit_job_status(
        &*deps.sink,
        env.profile,
        &env.project.id,
        &env.job,
        ctx.job_status,
        JobStatus::Done,
    ) {
        return JobReport {
            status: JobStatus::Blocked,
            failed_step: None,
            code: Some(err.code),
            usage: ctx.total_usage,
        };
    }
    ctx.job_status = JobStatus::Done;

    let ev = NotifyEvent {
        kind: NotifyKind::JobDone,
        profile: env.profile,
        project: env.project.id.clone(),
        workflow: plan.workflow.name.clone(),
        job: env.job.clone(),
        step: None,
        code: None,
        approval_id: None,
        tokens_total: Some(ctx.total_usage.total),
        ticket: env.ticket.clone(),
    };
    let _ = send_notification(&*deps.notifier, &*deps.sink, &ev);

    JobReport {
        status: JobStatus::Done,
        failed_step: None,
        code: None,
        usage: ctx.total_usage,
    }
}

async fn execute_step_with_retry(
    ctx: &mut ExecCtx<'_>,
    idx: usize,
    cancel: &CancellationToken,
) -> StepOutcome {
    let step = &ctx.plan.workflow.steps[idx];
    let first = execute_single_step(ctx, idx, &[], false, false, cancel).await;

    let StepOutcome::Failed {
        code,
        from_waiting_approval: false,
        no_retry: false,
    } = first
    else {
        return first;
    };

    let Some((target_id, extra_ctx)) =
        should_retry_on_fail(&step.id, step.on_fail.as_ref(), code, &mut ctx.retries_used)
    else {
        return first;
    };

    let Some(target_idx) = ctx
        .plan
        .workflow
        .steps
        .iter()
        .position(|s| s.id == target_id)
    else {
        return first;
    };

    let target_was_done = ctx
        .eval_records
        .get(&target_id)
        .is_some_and(|r| r.status == Some(StepStatus::Done));
    if target_was_done {
        if let Err(err) = emit_step_status(
            &*ctx.deps.sink,
            ctx.env.profile,
            &ctx.env.project.id,
            &ctx.env.job,
            &target_id,
            StepStatus::Done,
            StepStatus::Queued,
        ) {
            return StepOutcome::Failed {
                code: err.code,
                from_waiting_approval: false,
                no_retry: true,
            };
        }
    }

    let target_outcome =
        execute_single_step(ctx, target_idx, &extra_ctx, false, true, cancel).await;
    match target_outcome {
        StepOutcome::Done | StepOutcome::Skipped => {}
        other => return other,
    }

    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        &step.id,
        StepStatus::Blocked,
        StepStatus::Queued,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }

    execute_single_step(ctx, idx, &[], false, false, cancel).await
}

async fn execute_single_step(
    ctx: &mut ExecCtx<'_>,
    idx: usize,
    extra_context: &[String],
    skip_when_and_idempotency: bool,
    prefer_resume: bool,
    cancel: &CancellationToken,
) -> StepOutcome {
    let step = &ctx.plan.workflow.steps[idx];
    let planned = &ctx.plan.plan.steps[idx];

    if !skip_when_and_idempotency {
        if let Some(when_expr) = &planned.when {
            match eval_when_with_inputs(when_expr, &ctx.eval_records, &ctx.vars) {
                Ok(true) => {}
                Ok(false) => {
                    if let Err(err) = ctx.deps.sink.append(EventEnvelope {
                        seq: None,
                        ts_ms: now_ms(),
                        profile: ctx.env.profile,
                        project: ctx.env.project.id.clone(),
                        job: Some(ctx.env.job.clone()),
                        step: Some(step.id.clone()),
                        event: Event::StepSkipped {
                            reason: maestro_core::SkipReason::WhenFalse,
                        },
                    }) {
                        return StepOutcome::Failed {
                            code: err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    ctx.eval_records.insert(
                        step.id.clone(),
                        StepEvalRecord {
                            skipped: true,
                            status: Some(StepStatus::Queued),
                            ..StepEvalRecord::default()
                        },
                    );
                    return StepOutcome::Skipped;
                }
                Err(err) => {
                    if let Err(store_err) = emit_step_status(
                        &*ctx.deps.sink,
                        ctx.env.profile,
                        &ctx.env.project.id,
                        &ctx.env.job,
                        &step.id,
                        StepStatus::Queued,
                        StepStatus::Running,
                    ) {
                        return StepOutcome::Failed {
                            code: store_err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    if let Err(store_err) = emit_step_status(
                        &*ctx.deps.sink,
                        ctx.env.profile,
                        &ctx.env.project.id,
                        &ctx.env.job,
                        &step.id,
                        StepStatus::Running,
                        StepStatus::Blocked,
                    ) {
                        return StepOutcome::Failed {
                            code: store_err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    emit_step_finished(ctx, &step.id, Outcome::Failure(err.code), None);
                    return StepOutcome::Failed {
                        code: err.code,
                        from_waiting_approval: false,
                        no_retry: false,
                    };
                }
            }
        }
    }

    let mut already_running = false;
    let mut idempotency_started = false;

    if !skip_when_and_idempotency {
        if let Some(idem_key) = &step.idempotency {
            match ctx
                .deps
                .idempotency
                .begin(&ctx.env.project.id, idem_key, &ctx.env.job, &step.id)
            {
                Ok(IdempotencyState::Fresh) => {
                    idempotency_started = true;
                }
                Ok(IdempotencyState::AlreadyDone) => {
                    if let Err(err) = ctx.deps.sink.append(EventEnvelope {
                        seq: None,
                        ts_ms: now_ms(),
                        profile: ctx.env.profile,
                        project: ctx.env.project.id.clone(),
                        job: Some(ctx.env.job.clone()),
                        step: Some(step.id.clone()),
                        event: Event::StepSkipped {
                            reason: maestro_core::SkipReason::Idempotent,
                        },
                    }) {
                        return StepOutcome::Failed {
                            code: err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    ctx.eval_records.insert(
                        step.id.clone(),
                        StepEvalRecord {
                            skipped: true,
                            status: Some(StepStatus::Queued),
                            ..StepEvalRecord::default()
                        },
                    );
                    return StepOutcome::Skipped;
                }
                Ok(IdempotencyState::Uncertain) => {
                    if let Err(err) = emit_step_status(
                        &*ctx.deps.sink,
                        ctx.env.profile,
                        &ctx.env.project.id,
                        &ctx.env.job,
                        &step.id,
                        StepStatus::Queued,
                        StepStatus::Running,
                    ) {
                        return StepOutcome::Failed {
                            code: err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    already_running = true;
                    ctx.approval_seq += 1;
                    let aid = approval_id(&ctx.env.job, &step.id, ctx.approval_seq);
                    let summary = format!("¿re-ejecutar {}?", step.id);
                    ctx.job_status = JobStatus::WaitingApproval;
                    let outcome = wait_for_approval(
                        WaitApprovalParams {
                            profile: ctx.env.profile,
                            project: &ctx.env.project.id,
                            workflow: &ctx.plan.workflow.name,
                            job: &ctx.env.job,
                            step: &step.id,
                            approval_id: &aid,
                            summary: &summary,
                            ticket: ctx.env.ticket.as_deref(),
                            send_notify: true,
                            sink: &*ctx.deps.sink,
                            controls: &*ctx.deps.controls,
                            notifier: &*ctx.deps.notifier,
                        },
                        cancel,
                    )
                    .await;
                    match outcome {
                        Ok(ApprovalOutcome::Approved) => {
                            ctx.job_status = JobStatus::Running;
                            if let Err(err) = ctx.deps.idempotency.restart(
                                &ctx.env.project.id,
                                idem_key,
                                &ctx.env.job,
                                &step.id,
                            ) {
                                return fail_running_step(ctx, &step.id, err.code, None, true);
                            }
                            idempotency_started = true;
                        }
                        Ok(ApprovalOutcome::Rejected) => {
                            if let Err(err) = emit_step_status(
                                &*ctx.deps.sink,
                                ctx.env.profile,
                                &ctx.env.project.id,
                                &ctx.env.job,
                                &step.id,
                                StepStatus::WaitingApproval,
                                StepStatus::Blocked,
                            ) {
                                return StepOutcome::Failed {
                                    code: err.code,
                                    from_waiting_approval: true,
                                    no_retry: true,
                                };
                            }
                            emit_step_finished(
                                ctx,
                                &step.id,
                                Outcome::Failure(ErrorCode::PolicyDenied),
                                None,
                            );
                            return StepOutcome::Failed {
                                code: ErrorCode::PolicyDenied,
                                from_waiting_approval: true,
                                no_retry: true,
                            };
                        }
                        Ok(ApprovalOutcome::Cancelled) => {
                            return StepOutcome::Cancelled {
                                from_waiting_approval: true,
                            };
                        }
                        Err(err) => {
                            return StepOutcome::Failed {
                                code: err.code,
                                from_waiting_approval: true,
                                no_retry: true,
                            };
                        }
                    }
                }
                Err(err) => {
                    if let Err(store_err) = emit_step_status(
                        &*ctx.deps.sink,
                        ctx.env.profile,
                        &ctx.env.project.id,
                        &ctx.env.job,
                        &step.id,
                        StepStatus::Queued,
                        StepStatus::Running,
                    ) {
                        return StepOutcome::Failed {
                            code: store_err.code,
                            from_waiting_approval: false,
                            no_retry: true,
                        };
                    }
                    return fail_running_step(ctx, &step.id, err.code, None, true);
                }
            }
        }
    }

    if !already_running {
        if let Err(err) = emit_step_status(
            &*ctx.deps.sink,
            ctx.env.profile,
            &ctx.env.project.id,
            &ctx.env.job,
            &step.id,
            StepStatus::Queued,
            StepStatus::Running,
        ) {
            if let (true, Some(idem_key)) = (idempotency_started, step.idempotency.as_deref()) {
                let _ = ctx
                    .deps
                    .idempotency
                    .abort(&ctx.env.project.id, idem_key, &ctx.env.job);
            }
            return StepOutcome::Failed {
                code: err.code,
                from_waiting_approval: false,
                no_retry: true,
            };
        }
    }

    let outcome = match step.kind() {
        Some(StepKind::Fanout) | None => {
            fail_running_step(ctx, &step.id, ErrorCode::AdapterUnsupported, None, false)
        }
        Some(StepKind::Run) => execute_run_step(ctx, step, cancel).await,
        Some(StepKind::Role) => {
            execute_role_step(ctx, step, extra_context, prefer_resume, cancel).await
        }
        Some(StepKind::Approval) => execute_approval_step(ctx, step, cancel).await,
    };

    if let (true, StepOutcome::Failed { .. }, Some(idem_key)) =
        (idempotency_started, &outcome, step.idempotency.as_deref())
    {
        let _ = ctx
            .deps
            .idempotency
            .abort(&ctx.env.project.id, idem_key, &ctx.env.job);
    }

    outcome
}

async fn execute_run_step(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    cancel: &CancellationToken,
) -> StepOutcome {
    if step.for_each_repo == Some(ForEachRepo::Job) {
        return execute_for_each_repo_step(ctx, step, cancel).await;
    }

    let Some(segments) = ctx.plan.parsed_runs.get(&step.id) else {
        return fail_running_step(ctx, &step.id, ErrorCode::WorkflowInvalid, None, false);
    };

    let budget = resolve_step_budget(
        step,
        ctx.plan
            .workflow
            .defaults
            .as_ref()
            .and_then(|d| d.budget.as_ref()),
    );
    let timeout = Duration::from_secs(u64::from(budget.minutes) * 60);
    let path_env = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);

    let mut specs = Vec::with_capacity(segments.len());
    for seg in segments {
        match build_segment_spec(
            seg,
            &ctx.vars,
            &ctx.env.repo_root,
            &path_env,
            home.as_deref(),
            timeout,
        ) {
            Ok(spec) => specs.push(spec),
            Err(err) => return fail_running_step(ctx, &step.id, err.code, None, false),
        }
    }

    let mut combined_stdout = String::new();
    let mut lines_emitted = 0usize;
    let mut last_exit_code: Option<i32> = None;

    for spec in specs {
        if is_cancelled(ctx.deps, &ctx.env.job, cancel) {
            return StepOutcome::Cancelled {
                from_waiting_approval: false,
            };
        }

        let mut proc = match ctx.deps.shell.spawn(&spec).await {
            Ok(p) => p,
            Err(err) => return fail_running_step(ctx, &step.id, err.code, None, false),
        };

        let deadline = tokio::time::Instant::now() + timeout;
        let mut seg_stdout = String::new();

        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    let _ = proc.terminate(TERMINATE_GRACE).await;
                    return StepOutcome::Cancelled { from_waiting_approval: false };
                }
                () = tokio::time::sleep_until(deadline) => {
                    let _ = proc.terminate(TERMINATE_GRACE).await;
                    return fail_running_step(ctx, &step.id, ErrorCode::Timeout, None, false);
                }
                () = tokio::time::sleep(CONTROL_POLL_INTERVAL) => {
                    if check_cancel_control(&*ctx.deps.controls, &ctx.env.job).unwrap_or(false) {
                        let _ = proc.terminate(TERMINATE_GRACE).await;
                        return StepOutcome::Cancelled { from_waiting_approval: false };
                    }
                }
                maybe_line = proc.next_stdout_line() => {
                    match maybe_line {
                        Some(line) => {
                            if lines_emitted < MAX_LOG_LINES_PER_STEP {
                                let _ = ctx.deps.sink.append(EventEnvelope {
                                    seq: None,
                                    ts_ms: now_ms(),
                                    profile: ctx.env.profile,
                                    project: ctx.env.project.id.clone(),
                                    job: Some(ctx.env.job.clone()),
                                    step: Some(step.id.clone()),
                                    event: Event::log_line(None, &line),
                                });
                                lines_emitted += 1;
                            }
                            if !seg_stdout.is_empty() {
                                seg_stdout.push('\n');
                            }
                            seg_stdout.push_str(&line);
                            if combined_stdout.len() + seg_stdout.len() > RUN_STDOUT_MAX_BYTES {
                                let _ = proc.terminate(TERMINATE_GRACE).await;
                                return fail_running_step(ctx, &step.id, ErrorCode::OutputInvalid, None, false);
                            }
                        }
                        None => break,
                    }
                }
            }
        }

        let exit = proc.wait().await;
        let _ = ctx.deps.sink.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: ctx.env.profile,
            project: ctx.env.project.id.clone(),
            job: Some(ctx.env.job.clone()),
            step: Some(step.id.clone()),
            event: Event::ProcessExited {
                pid: proc.pid(),
                exit,
            },
        });

        if !combined_stdout.is_empty() && !seg_stdout.is_empty() {
            combined_stdout.push('\n');
        }
        combined_stdout.push_str(&seg_stdout);
        last_exit_code = exit.code;

        if exit.cancelled {
            return StepOutcome::Cancelled {
                from_waiting_approval: false,
            };
        }
        if exit.timed_out {
            return fail_running_step(ctx, &step.id, ErrorCode::Timeout, exit.code, false);
        }
        if exit.code != Some(0) || exit.signal.is_some() {
            let stderr = proc.stderr_tail();
            let combined = if stderr.is_empty() {
                combined_stdout
            } else if combined_stdout.is_empty() {
                stderr
            } else {
                format!("{combined_stdout}\n{stderr}")
            };
            ctx.last_run_failure = Some(combined);
            return fail_running_step(ctx, &step.id, ErrorCode::Unknown, exit.code, false);
        }
    }

    let mut json_out = None;
    if let Some(out_name) = &step.out {
        if let Err(err) = validate_json_output(
            out_name,
            &combined_stdout,
            step.output_schema.as_deref(),
            &ctx.env.repo_root,
        ) {
            return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
        }
        if out_name.ends_with(".json") {
            json_out = serde_json::from_str(&combined_stdout).ok();
        }
        if let Err(err) = write_artifact(WriteArtifactParams {
            repo_root: &ctx.env.repo_root,
            job: &ctx.env.job,
            step: &step.id,
            profile: ctx.env.profile,
            project: &ctx.env.project.id,
            rel_name: out_name,
            content: combined_stdout.as_bytes(),
            sink: &*ctx.deps.sink,
        }) {
            return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
        }
        ctx.prior_outputs.insert(out_name.clone());
    }

    if let Some(idem_key) = &step.idempotency {
        if let Err(err) = ctx.deps.idempotency.complete(&ctx.env.project.id, idem_key) {
            return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
        }
    }

    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        &step.id,
        StepStatus::Running,
        StepStatus::Done,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }
    emit_step_finished(ctx, &step.id, Outcome::Success, last_exit_code);

    ctx.eval_records.insert(
        step.id.clone(),
        StepEvalRecord {
            skipped: false,
            exit_code: last_exit_code,
            ok: Some(true),
            status: Some(StepStatus::Done),
            json_out,
        },
    );

    StepOutcome::Done
}

enum SegmentOutcome {
    Finished {
        stdout: String,
        stderr: String,
        exit: maestro_core::ExitStatusInfo,
    },
    Cancelled,
    TimedOut,
    Failed(ErrorCode),
}

async fn run_segment_bounded(
    ctx: &ExecCtx<'_>,
    step_id: &StepId,
    spec: &maestro_adapters::CommandSpec,
    timeout: Duration,
    max_capture_bytes: usize,
    lines_emitted: &mut usize,
    cancel: &CancellationToken,
) -> SegmentOutcome {
    if is_cancelled(ctx.deps, &ctx.env.job, cancel) {
        return SegmentOutcome::Cancelled;
    }

    let mut proc = match ctx.deps.shell.spawn(spec).await {
        Ok(p) => p,
        Err(err) => return SegmentOutcome::Failed(err.code),
    };

    let deadline = tokio::time::Instant::now() + timeout;
    let mut seg_stdout = String::new();
    let mut truncated = false;

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = proc.terminate(TERMINATE_GRACE).await;
                return SegmentOutcome::Cancelled;
            }
            () = tokio::time::sleep_until(deadline) => {
                let _ = proc.terminate(TERMINATE_GRACE).await;
                return SegmentOutcome::TimedOut;
            }
            () = tokio::time::sleep(CONTROL_POLL_INTERVAL) => {
                if check_cancel_control(&*ctx.deps.controls, &ctx.env.job).unwrap_or(false) {
                    let _ = proc.terminate(TERMINATE_GRACE).await;
                    return SegmentOutcome::Cancelled;
                }
            }
            maybe_line = proc.next_stdout_line() => {
                match maybe_line {
                    Some(line) => {
                        if *lines_emitted < MAX_LOG_LINES_PER_STEP {
                            let _ = ctx.deps.sink.append(EventEnvelope {
                                seq: None,
                                ts_ms: now_ms(),
                                profile: ctx.env.profile,
                                project: ctx.env.project.id.clone(),
                                job: Some(ctx.env.job.clone()),
                                step: Some(step_id.clone()),
                                event: Event::log_line(None, &line),
                            });
                            *lines_emitted += 1;
                        }
                        if !truncated {
                            let extra = usize::from(!seg_stdout.is_empty()) + line.len();
                            if seg_stdout.len() + extra <= max_capture_bytes {
                                if !seg_stdout.is_empty() {
                                    seg_stdout.push('\n');
                                }
                                seg_stdout.push_str(&line);
                            } else {
                                let remaining = max_capture_bytes.saturating_sub(seg_stdout.len());
                                if remaining > 1 {
                                    if !seg_stdout.is_empty() {
                                        seg_stdout.push('\n');
                                    }
                                    let avail = max_capture_bytes.saturating_sub(seg_stdout.len());
                                    let mut end = avail.min(line.len());
                                    while end > 0 && !line.is_char_boundary(end) {
                                        end -= 1;
                                    }
                                    seg_stdout.push_str(&line[..end]);
                                }
                                truncated = true;
                            }
                        }
                    }
                    None => break,
                }
            }
        }
    }

    let exit = proc.wait().await;
    let _ = ctx.deps.sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile: ctx.env.profile,
        project: ctx.env.project.id.clone(),
        job: Some(ctx.env.job.clone()),
        step: Some(step_id.clone()),
        event: Event::ProcessExited {
            pid: proc.pid(),
            exit,
        },
    });

    if exit.cancelled {
        return SegmentOutcome::Cancelled;
    }
    if exit.timed_out {
        return SegmentOutcome::TimedOut;
    }

    if truncated {
        seg_stdout.push_str("\n[truncado]");
    }
    let stderr = proc.stderr_tail();
    SegmentOutcome::Finished {
        stdout: seg_stdout,
        stderr,
        exit,
    }
}

async fn execute_for_each_repo_step(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    cancel: &CancellationToken,
) -> StepOutcome {
    let budget = resolve_step_budget(
        step,
        ctx.plan
            .workflow
            .defaults
            .as_ref()
            .and_then(|d| d.budget.as_ref()),
    );
    let timeout = Duration::from_secs(u64::from(budget.minutes) * 60);
    let path_env = std::env::var("PATH").unwrap_or_default();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let repos = ctx.job_repos.clone();
    let mut lines_emitted = 0usize;

    if ctx.plan.for_each_repo_check.contains(&step.id) {
        let mut combined_checks = String::new();
        let mut any_failed = false;
        let mut first_fail_code = ErrorCode::Unknown;
        let mut last_exit_code: Option<i32> = Some(0);
        let per_repo_cap = (RUN_STDOUT_MAX_BYTES / repos.len().max(1)).max(ITEM_MAX_BYTES);

        for repo in &repos {
            let Some(argv) = repo.check.as_deref().filter(|a| !a.is_empty()) else {
                continue;
            };
            let cmd_display = argv.join(" ");
            let seg = match ParsedCommandSegment::from_argv(argv, &ctx.env.guard) {
                Ok(seg) => seg,
                Err((code, msg)) => {
                    any_failed = true;
                    first_fail_code = code;
                    last_exit_code = None;
                    combined_checks.push_str(&format!(
                        "### {} — {} — exit error\n{}\n\n",
                        repo.name, cmd_display, msg
                    ));
                    continue;
                }
            };
            let spec = match build_segment_spec(
                &seg,
                &ctx.vars,
                &repo.path,
                &path_env,
                home.as_deref(),
                timeout,
            ) {
                Ok(s) => s,
                Err(err) => {
                    any_failed = true;
                    first_fail_code = err.code;
                    last_exit_code = None;
                    combined_checks.push_str(&format!(
                        "### {} — {} — exit error\n{}\n\n",
                        repo.name, cmd_display, err.message
                    ));
                    continue;
                }
            };

            match run_segment_bounded(
                ctx,
                &step.id,
                &spec,
                timeout,
                per_repo_cap,
                &mut lines_emitted,
                cancel,
            )
            .await
            {
                SegmentOutcome::Cancelled => {
                    return StepOutcome::Cancelled {
                        from_waiting_approval: false,
                    };
                }
                SegmentOutcome::TimedOut => {
                    any_failed = true;
                    first_fail_code = ErrorCode::Timeout;
                    last_exit_code = None;
                    combined_checks.push_str(&format!(
                        "### {} — {} — exit timeout\n[timed out]\n\n",
                        repo.name, cmd_display
                    ));
                }
                SegmentOutcome::Failed(code) => {
                    any_failed = true;
                    first_fail_code = code;
                    last_exit_code = None;
                    combined_checks.push_str(&format!(
                        "### {} — {} — exit error\n[spawn failed: {code}]\n\n",
                        repo.name, cmd_display
                    ));
                }
                SegmentOutcome::Finished {
                    stdout,
                    stderr,
                    exit,
                } => {
                    let exit_label = if let Some(code) = exit.code {
                        code.to_string()
                    } else if let Some(sig) = exit.signal {
                        format!("signal {sig}")
                    } else {
                        "error".to_owned()
                    };
                    let body = if stderr.is_empty() {
                        stdout
                    } else if stdout.is_empty() {
                        stderr
                    } else {
                        format!("{stdout}\n{stderr}")
                    };
                    combined_checks.push_str(&format!(
                        "### {} — {} — exit {}\n{}\n\n",
                        repo.name, cmd_display, exit_label, body
                    ));
                    if exit.code != Some(0) || exit.signal.is_some() {
                        if !any_failed {
                            first_fail_code = ErrorCode::Unknown;
                        }
                        any_failed = true;
                        last_exit_code = exit.code;
                    }
                }
            }
        }

        // E11: always write checks artifact even when a check failed.
        if let Some(out_name) = &step.out {
            if let Err(err) = write_artifact(WriteArtifactParams {
                repo_root: &ctx.env.repo_root,
                job: &ctx.env.job,
                step: &step.id,
                profile: ctx.env.profile,
                project: &ctx.env.project.id,
                rel_name: out_name,
                content: combined_checks.as_bytes(),
                sink: &*ctx.deps.sink,
            }) {
                return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
            }
            ctx.prior_outputs.insert(out_name.clone());
        }

        if any_failed {
            ctx.last_run_failure = Some(combined_checks);
            return fail_running_step(ctx, &step.id, first_fail_code, last_exit_code, false);
        }

        return finalize_run_step_success(ctx, step, last_exit_code, None);
    }

    let Some(segments) = ctx.plan.parsed_runs.get(&step.id).cloned() else {
        return fail_running_step(ctx, &step.id, ErrorCode::WorkflowInvalid, None, false);
    };

    let out_template = step.out.clone();
    let per_repo_artifacts = out_template
        .as_deref()
        .is_some_and(|tpl| tpl.contains("${repo}"));
    let mut combined_out = String::new();
    let mut last_exit_code: Option<i32> = Some(0);
    let mut produced_names: Vec<String> = Vec::new();

    for repo in &repos {
        let mut repo_stdout = String::new();
        for seg in &segments {
            let spec = match build_segment_spec(
                seg,
                &ctx.vars,
                &repo.path,
                &path_env,
                home.as_deref(),
                timeout,
            ) {
                Ok(s) => s,
                Err(err) => return fail_running_step(ctx, &step.id, err.code, None, false),
            };
            let cap = if per_repo_artifacts {
                ITEM_MAX_BYTES
            } else {
                RUN_STDOUT_MAX_BYTES
            };
            match run_segment_bounded(
                ctx,
                &step.id,
                &spec,
                timeout,
                cap,
                &mut lines_emitted,
                cancel,
            )
            .await
            {
                SegmentOutcome::Cancelled => {
                    return StepOutcome::Cancelled {
                        from_waiting_approval: false,
                    };
                }
                SegmentOutcome::TimedOut => {
                    return fail_running_step(ctx, &step.id, ErrorCode::Timeout, None, false);
                }
                SegmentOutcome::Failed(code) => {
                    return fail_running_step(ctx, &step.id, code, None, false);
                }
                SegmentOutcome::Finished {
                    stdout,
                    stderr,
                    exit,
                } => {
                    last_exit_code = exit.code;
                    if !repo_stdout.is_empty() && !stdout.is_empty() {
                        repo_stdout.push('\n');
                    }
                    repo_stdout.push_str(&stdout);
                    if exit.code != Some(0) || exit.signal.is_some() {
                        let combined = if stderr.is_empty() {
                            repo_stdout
                        } else if repo_stdout.is_empty() {
                            stderr
                        } else {
                            format!("{repo_stdout}\n{stderr}")
                        };
                        ctx.last_run_failure = Some(combined);
                        return fail_running_step(
                            ctx,
                            &step.id,
                            ErrorCode::Unknown,
                            exit.code,
                            false,
                        );
                    }
                }
            }
        }

        if let Some(tpl) = &out_template {
            if per_repo_artifacts {
                let concrete_name = tpl.replace("${repo}", &repo.name);
                if let Err(err) = write_artifact(WriteArtifactParams {
                    repo_root: &ctx.env.repo_root,
                    job: &ctx.env.job,
                    step: &step.id,
                    profile: ctx.env.profile,
                    project: &ctx.env.project.id,
                    rel_name: &concrete_name,
                    content: repo_stdout.as_bytes(),
                    sink: &*ctx.deps.sink,
                }) {
                    return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
                }
                ctx.prior_outputs.insert(concrete_name.clone());
                produced_names.push(concrete_name);
            } else {
                combined_out.push_str(&format!("### repo {}\n{}\n", repo.name, repo_stdout));
            }
        }
    }

    if let Some(tpl) = &out_template {
        if per_repo_artifacts {
            ctx.prior_outputs.insert(tpl.clone());
            ctx.expanded_outputs.insert(tpl.clone(), produced_names);
        } else {
            if let Err(err) = write_artifact(WriteArtifactParams {
                repo_root: &ctx.env.repo_root,
                job: &ctx.env.job,
                step: &step.id,
                profile: ctx.env.profile,
                project: &ctx.env.project.id,
                rel_name: tpl,
                content: combined_out.as_bytes(),
                sink: &*ctx.deps.sink,
            }) {
                return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
            }
            ctx.prior_outputs.insert(tpl.clone());
        }
    }

    finalize_run_step_success(ctx, step, last_exit_code, None)
}

fn finalize_run_step_success(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    last_exit_code: Option<i32>,
    json_out: Option<serde_json::Value>,
) -> StepOutcome {
    if let Some(idem_key) = &step.idempotency {
        if let Err(err) = ctx.deps.idempotency.complete(&ctx.env.project.id, idem_key) {
            return fail_running_step(ctx, &step.id, err.code, last_exit_code, false);
        }
    }

    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        &step.id,
        StepStatus::Running,
        StepStatus::Done,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }
    emit_step_finished(ctx, &step.id, Outcome::Success, last_exit_code);

    ctx.eval_records.insert(
        step.id.clone(),
        StepEvalRecord {
            skipped: false,
            exit_code: last_exit_code,
            ok: Some(true),
            status: Some(StepStatus::Done),
            json_out,
        },
    );

    StepOutcome::Done
}

async fn execute_role_step(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    extra_context: &[String],
    prefer_resume: bool,
    cancel: &CancellationToken,
) -> StepOutcome {
    let Some(role) = step.role else {
        return fail_running_step(ctx, &step.id, ErrorCode::WorkflowInvalid, None, false);
    };

    let attempt = {
        let entry = ctx.step_attempts.entry(step.id.clone()).or_insert(0);
        *entry += 1;
        *entry
    };

    let budget = resolve_step_budget(
        step,
        ctx.plan
            .workflow
            .defaults
            .as_ref()
            .and_then(|d| d.budget.as_ref()),
    );

    let job_repo_pairs: Vec<(String, PathBuf)> = ctx
        .job_repos
        .iter()
        .map(|r| (r.name.clone(), r.path.clone()))
        .collect();

    let bundle = match build_context_bundle(ContextRequest {
        role,
        skill: step.skill.as_deref(),
        refs: &step.context,
        extra_refs: extra_context,
        prior_outputs: &ctx.prior_outputs,
        expanded_outputs: &ctx.expanded_outputs,
        input_specs: &ctx.plan.workflow.inputs,
        resolved_inputs: &ctx.vars,
        repo_root: &ctx.env.repo_root,
        job_dir: &ctx.job_dir,
        last_run_failure: ctx.last_run_failure.as_deref(),
        job_repos: &job_repo_pairs,
    })
    .await
    {
        Ok(b) => b,
        Err(err) => return fail_running_step(ctx, &step.id, err.code, None, false),
    };

    for msg in &bundle.warnings {
        let _ = ctx.deps.sink.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: ctx.env.profile,
            project: ctx.env.project.id.clone(),
            job: Some(ctx.env.job.clone()),
            step: Some(step.id.clone()),
            event: Event::Warning {
                code: ErrorCode::OutputInvalid,
                message: msg.clone(),
            },
        });
    }

    let checkpoint = Checkpoint {
        version: 1,
        job: ctx.env.job.as_str().to_owned(),
        step: step.id.as_str().to_owned(),
        role: role_slug(role).to_owned(),
        attempt,
        prompt_version: bundle.prompt_version,
        context: bundle.items,
        previous: None,
    };

    let checkpoint_path = match write_checkpoint(
        &ctx.env.repo_root,
        &ctx.env.job,
        &step.id,
        ctx.env.profile,
        &ctx.env.project.id,
        &checkpoint,
        &*ctx.deps.sink,
    ) {
        Ok(p) => p,
        Err(err) => return fail_running_step(ctx, &step.id, err.code, None, false),
    };

    let resume = if prefer_resume {
        find_recorded_session(&ctx.recorded_sessions, &step.id)
    } else {
        None
    };

    let req = RoleRequest {
        project: ctx.env.project.id.clone(),
        workflow: ctx.plan.workflow.name.clone(),
        job: ctx.env.job.clone(),
        step: step.id.clone(),
        role: role_slug(role).to_owned(),
        attempt,
        prompt: bundle.prompt,
        mcp: step.mcp.clone().unwrap_or_default(),
        budget,
        cwd: ctx.env.repo_root.clone(),
        repos: ctx.repo_mounts.clone(),
        checkpoint: checkpoint_path.clone(),
        resume,
        extra_allowed_tools: Vec::new(),
    };

    let scope_before = capture_scope_snapshot(&ctx.repo_mounts, &ctx.env.locked_other_repos).await;
    let report = run_role_with_cancel_poll(ctx, req, cancel).await;
    ctx.total_usage += report.result.usage;

    if let Some(modified_repo) = verify_scope_snapshot(&scope_before).await {
        let _ = ctx.deps.sink.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: ctx.env.profile,
            project: ctx.env.project.id.clone(),
            job: Some(ctx.env.job.clone()),
            step: Some(step.id.clone()),
            event: Event::Warning {
                code: ErrorCode::OutOfScopeWrite,
                message: format!(
                    "repo {modified_repo} modificado fuera del alcance del job (¿lo editaste a mano?)"
                ),
            },
        });
        return fail_running_step(
            ctx,
            &step.id,
            ErrorCode::OutOfScopeWrite,
            report.result.exit.code,
            true,
        );
    }

    if let Some(sid) = &report.result.external_session_id {
        if report.result.is_success() || report.result.error_code() == Some(ErrorCode::PolicyDenied)
        {
            ctx.recorded_sessions
                .insert((step.id.clone(), report.agent), sid.clone());
        }
    }

    match report.result.outcome {
        Outcome::Success => finalize_role_success(
            ctx,
            step,
            &report.result.response_text,
            report.result.exit.code,
        ),
        Outcome::Failure(ErrorCode::Cancelled) => StepOutcome::Cancelled {
            from_waiting_approval: false,
        },
        Outcome::Failure(ErrorCode::PolicyDenied)
            if is_agy_success_with_only_command_denials(&report.result)
                && has_later_active_checks_step(ctx, step) =>
        {
            let count = report.result.permission_denials.len();
            let _ = ctx.deps.sink.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: ctx.env.profile,
                project: ctx.env.project.id.clone(),
                job: Some(ctx.env.job.clone()),
                step: Some(step.id.clone()),
                event: Event::Warning {
                    code: ErrorCode::PolicyDenied,
                    message: format!(
                        "agy pidió correr {count} comando(s); no se ejecutaron (los checks los corre maestro)"
                    ),
                },
            });
            finalize_role_success(
                ctx,
                step,
                &report.result.response_text,
                report.result.exit.code,
            )
        }
        Outcome::Failure(ErrorCode::PolicyDenied)
            if !report.result.permission_denials.is_empty() =>
        {
            let denials = report.result.permission_denials.clone();
            let _ = ctx.deps.sink.append(EventEnvelope {
                seq: None,
                ts_ms: now_ms(),
                profile: ctx.env.profile,
                project: ctx.env.project.id.clone(),
                job: Some(ctx.env.job.clone()),
                step: Some(step.id.clone()),
                event: Event::PermissionDenied {
                    agent: report.agent,
                    tools: denials.clone(),
                },
            });

            ctx.approval_seq += 1;
            let aid = approval_id(&ctx.env.job, &step.id, ctx.approval_seq);
            let formatted = format_permission_approval_for_repos(
                report.agent,
                &denials,
                &report.result.denied_tool_rules,
                &job_repo_pairs,
                ctx.cwd_repo.as_deref(),
            );
            if let Some(detail) = &formatted.full_detail {
                let detail_name = format!("approval-{}.txt", ctx.approval_seq);
                let _ = write_artifact(WriteArtifactParams {
                    repo_root: &ctx.env.repo_root,
                    job: &ctx.env.job,
                    step: &step.id,
                    profile: ctx.env.profile,
                    project: &ctx.env.project.id,
                    rel_name: &detail_name,
                    content: detail.as_bytes(),
                    sink: &*ctx.deps.sink,
                });
            }
            let summary = formatted.summary;
            ctx.job_status = JobStatus::WaitingApproval;
            let approval_res = wait_for_approval(
                WaitApprovalParams {
                    profile: ctx.env.profile,
                    project: &ctx.env.project.id,
                    workflow: &ctx.plan.workflow.name,
                    job: &ctx.env.job,
                    step: &step.id,
                    approval_id: &aid,
                    summary: &summary,
                    ticket: ctx.env.ticket.as_deref(),
                    send_notify: true,
                    sink: &*ctx.deps.sink,
                    controls: &*ctx.deps.controls,
                    notifier: &*ctx.deps.notifier,
                },
                cancel,
            )
            .await;

            match approval_res {
                Ok(ApprovalOutcome::Approved) => {
                    ctx.job_status = JobStatus::Running;
                    let extra_tools = if report.agent == AgentKind::Claude {
                        if report.result.denied_tool_rules.is_empty() {
                            let _ = ctx.deps.sink.append(EventEnvelope {
                                seq: None,
                                ts_ms: now_ms(),
                                profile: ctx.env.profile,
                                project: ctx.env.project.id.clone(),
                                job: Some(ctx.env.job.clone()),
                                step: Some(step.id.clone()),
                                event: Event::Warning {
                                    code: ErrorCode::PolicyDenied,
                                    message: "no exact allowedTools rule; blocking".to_owned(),
                                },
                            });
                            return fail_running_step(
                                ctx,
                                &step.id,
                                ErrorCode::PolicyDenied,
                                report.result.exit.code,
                                true,
                            );
                        }
                        report.result.denied_tool_rules.clone()
                    } else {
                        Vec::new()
                    };
                    let resume_req = ctx
                        .recorded_sessions
                        .get(&(step.id.clone(), report.agent))
                        .map(|sid| ResumeRequest {
                            agent: report.agent,
                            external_id: sid.clone(),
                        });
                    let granted_label = if !extra_tools.is_empty() {
                        extra_tools.join(", ")
                    } else {
                        denials.join(", ")
                    };
                    let continue_prompt =
                        format!("permission granted for {granted_label}; continue");
                    let retry_req = RoleRequest {
                        project: ctx.env.project.id.clone(),
                        workflow: ctx.plan.workflow.name.clone(),
                        job: ctx.env.job.clone(),
                        step: step.id.clone(),
                        role: role_slug(role).to_owned(),
                        attempt: attempt + 1,
                        prompt: continue_prompt,
                        mcp: step.mcp.clone().unwrap_or_default(),
                        budget,
                        cwd: ctx.env.repo_root.clone(),
                        repos: ctx.repo_mounts.clone(),
                        checkpoint: checkpoint_path,
                        resume: resume_req,
                        extra_allowed_tools: extra_tools,
                    };
                    let scope_before_retry =
                        capture_scope_snapshot(&ctx.repo_mounts, &ctx.env.locked_other_repos).await;
                    let retry_report = run_role_with_cancel_poll(ctx, retry_req, cancel).await;
                    ctx.total_usage += retry_report.result.usage;
                    if let Some(modified_repo) = verify_scope_snapshot(&scope_before_retry).await {
                        let _ = ctx.deps.sink.append(EventEnvelope {
                            seq: None,
                            ts_ms: now_ms(),
                            profile: ctx.env.profile,
                            project: ctx.env.project.id.clone(),
                            job: Some(ctx.env.job.clone()),
                            step: Some(step.id.clone()),
                            event: Event::Warning {
                                code: ErrorCode::OutOfScopeWrite,
                                message: format!(
                                    "repo {modified_repo} modificado fuera del alcance del job (¿lo editaste a mano?)"
                                ),
                            },
                        });
                        return fail_running_step(
                            ctx,
                            &step.id,
                            ErrorCode::OutOfScopeWrite,
                            retry_report.result.exit.code,
                            true,
                        );
                    }
                    match retry_report.result.outcome {
                        Outcome::Success => finalize_role_success(
                            ctx,
                            step,
                            &retry_report.result.response_text,
                            retry_report.result.exit.code,
                        ),
                        Outcome::Failure(ErrorCode::Cancelled) => StepOutcome::Cancelled {
                            from_waiting_approval: false,
                        },
                        Outcome::Failure(code) => {
                            let no_retry = retry_report.fell_back
                                || is_non_retryable_result(&retry_report.result);
                            fail_running_step(
                                ctx,
                                &step.id,
                                code,
                                retry_report.result.exit.code,
                                no_retry,
                            )
                        }
                    }
                }
                Ok(ApprovalOutcome::Rejected) => {
                    if let Err(err) = emit_step_status(
                        &*ctx.deps.sink,
                        ctx.env.profile,
                        &ctx.env.project.id,
                        &ctx.env.job,
                        &step.id,
                        StepStatus::WaitingApproval,
                        StepStatus::Blocked,
                    ) {
                        return StepOutcome::Failed {
                            code: err.code,
                            from_waiting_approval: true,
                            no_retry: true,
                        };
                    }
                    emit_step_finished(
                        ctx,
                        &step.id,
                        Outcome::Failure(ErrorCode::PolicyDenied),
                        None,
                    );
                    StepOutcome::Failed {
                        code: ErrorCode::PolicyDenied,
                        from_waiting_approval: true,
                        no_retry: true,
                    }
                }
                Ok(ApprovalOutcome::Cancelled) => StepOutcome::Cancelled {
                    from_waiting_approval: true,
                },
                Err(err) => StepOutcome::Failed {
                    code: err.code,
                    from_waiting_approval: true,
                    no_retry: true,
                },
            }
        }
        Outcome::Failure(code) => {
            let no_retry = report.fell_back || is_non_retryable_result(&report.result);
            fail_running_step(ctx, &step.id, code, report.result.exit.code, no_retry)
        }
    }
}

fn finalize_role_success(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    response_text: &Option<String>,
    exit_code: Option<i32>,
) -> StepOutcome {
    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        &step.id,
        StepStatus::Running,
        StepStatus::Verifying,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }

    let mut json_out = None;
    if let Some(out_name) = &step.out {
        let content = response_text.as_deref().unwrap_or("");
        if let Err(err) = validate_json_output(
            out_name,
            content,
            step.output_schema.as_deref(),
            &ctx.env.repo_root,
        ) {
            if let Err(store_err) = emit_step_status(
                &*ctx.deps.sink,
                ctx.env.profile,
                &ctx.env.project.id,
                &ctx.env.job,
                &step.id,
                StepStatus::Verifying,
                StepStatus::Blocked,
            ) {
                return StepOutcome::Failed {
                    code: store_err.code,
                    from_waiting_approval: false,
                    no_retry: true,
                };
            }
            emit_step_finished(ctx, &step.id, Outcome::Failure(err.code), exit_code);
            return StepOutcome::Failed {
                code: err.code,
                from_waiting_approval: false,
                no_retry: false,
            };
        }
        if out_name.ends_with(".json") {
            json_out = serde_json::from_str(content).ok();
        }
        if let Err(err) = write_artifact(WriteArtifactParams {
            repo_root: &ctx.env.repo_root,
            job: &ctx.env.job,
            step: &step.id,
            profile: ctx.env.profile,
            project: &ctx.env.project.id,
            rel_name: out_name,
            content: content.as_bytes(),
            sink: &*ctx.deps.sink,
        }) {
            if let Err(store_err) = emit_step_status(
                &*ctx.deps.sink,
                ctx.env.profile,
                &ctx.env.project.id,
                &ctx.env.job,
                &step.id,
                StepStatus::Verifying,
                StepStatus::Blocked,
            ) {
                return StepOutcome::Failed {
                    code: store_err.code,
                    from_waiting_approval: false,
                    no_retry: true,
                };
            }
            emit_step_finished(ctx, &step.id, Outcome::Failure(err.code), exit_code);
            return StepOutcome::Failed {
                code: err.code,
                from_waiting_approval: false,
                no_retry: false,
            };
        }
        ctx.prior_outputs.insert(out_name.clone());
    }

    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        &step.id,
        StepStatus::Verifying,
        StepStatus::Done,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }
    emit_step_finished(ctx, &step.id, Outcome::Success, exit_code);

    ctx.eval_records.insert(
        step.id.clone(),
        StepEvalRecord {
            skipped: false,
            exit_code,
            ok: Some(true),
            status: Some(StepStatus::Done),
            json_out,
        },
    );

    StepOutcome::Done
}

async fn execute_approval_step(
    ctx: &mut ExecCtx<'_>,
    step: &Step,
    cancel: &CancellationToken,
) -> StepOutcome {
    let Some(spec) = &step.approval else {
        return fail_running_step(ctx, &step.id, ErrorCode::WorkflowInvalid, None, false);
    };

    ctx.approval_seq += 1;
    let aid = approval_id(&ctx.env.job, &step.id, ctx.approval_seq);
    let summary = spec.action.clone().unwrap_or_else(|| match &spec.show {
        ApprovalShow::One(s) => format!("approval: {s}"),
        ApprovalShow::Many(v) => format!("approval: {}", v.join(", ")),
    });
    let send_notify = !matches!(spec.notify, Some(NotifyMode::None));
    ctx.job_status = JobStatus::WaitingApproval;

    let outcome = wait_for_approval(
        WaitApprovalParams {
            profile: ctx.env.profile,
            project: &ctx.env.project.id,
            workflow: &ctx.plan.workflow.name,
            job: &ctx.env.job,
            step: &step.id,
            approval_id: &aid,
            summary: &summary,
            ticket: ctx.env.ticket.as_deref(),
            send_notify,
            sink: &*ctx.deps.sink,
            controls: &*ctx.deps.controls,
            notifier: &*ctx.deps.notifier,
        },
        cancel,
    )
    .await;

    match outcome {
        Ok(ApprovalOutcome::Approved) => {
            ctx.job_status = JobStatus::Running;
            if let Err(err) = emit_step_status(
                &*ctx.deps.sink,
                ctx.env.profile,
                &ctx.env.project.id,
                &ctx.env.job,
                &step.id,
                StepStatus::Running,
                StepStatus::Done,
            ) {
                return StepOutcome::Failed {
                    code: err.code,
                    from_waiting_approval: false,
                    no_retry: true,
                };
            }
            emit_step_finished(ctx, &step.id, Outcome::Success, None);
            ctx.eval_records.insert(
                step.id.clone(),
                StepEvalRecord {
                    skipped: false,
                    exit_code: None,
                    ok: Some(true),
                    status: Some(StepStatus::Done),
                    json_out: None,
                },
            );
            StepOutcome::Done
        }
        Ok(ApprovalOutcome::Rejected) => {
            if let Err(err) = emit_step_status(
                &*ctx.deps.sink,
                ctx.env.profile,
                &ctx.env.project.id,
                &ctx.env.job,
                &step.id,
                StepStatus::WaitingApproval,
                StepStatus::Blocked,
            ) {
                return StepOutcome::Failed {
                    code: err.code,
                    from_waiting_approval: true,
                    no_retry: true,
                };
            }
            emit_step_finished(
                ctx,
                &step.id,
                Outcome::Failure(ErrorCode::PolicyDenied),
                None,
            );
            StepOutcome::Failed {
                code: ErrorCode::PolicyDenied,
                from_waiting_approval: true,
                no_retry: true,
            }
        }
        Ok(ApprovalOutcome::Cancelled) => StepOutcome::Cancelled {
            from_waiting_approval: true,
        },
        Err(err) => StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: true,
            no_retry: true,
        },
    }
}

async fn run_role_with_cancel_poll(
    ctx: &ExecCtx<'_>,
    req: RoleRequest,
    cancel: &CancellationToken,
) -> maestro_core::RoleReport {
    let step_cancel = cancel.child_token();
    let roles = Arc::clone(&ctx.deps.roles);
    let fut = roles.run_role(req, step_cancel.clone());
    tokio::pin!(fut);

    loop {
        tokio::select! {
            report = &mut fut => return report,
            () = tokio::time::sleep(CONTROL_POLL_INTERVAL) => {
                if check_cancel_control(&*ctx.deps.controls, &ctx.env.job).unwrap_or(false) {
                    step_cancel.cancel();
                }
            }
        }
    }
}

fn is_agy_success_with_only_command_denials(result: &ExecutionResult) -> bool {
    if result.agent != AgentKind::Agy
        || result.outcome != Outcome::Failure(ErrorCode::PolicyDenied)
        || result.permission_denials.is_empty()
        || result.exit.code != Some(0)
        || result.exit.timed_out
        || result.exit.cancelled
    {
        return false;
    }
    if !result
        .error_detail
        .as_deref()
        .is_some_and(|d| d.contains("(SUCCESS)"))
    {
        return false;
    }
    result
        .permission_denials
        .iter()
        .all(|d| is_agy_command_denial(d))
}

/// Decision D8 / 0004 E11: agy command-only denials may continue with a Warning only when the
/// workflow contains a later `checks` `run:` step that is active (either legacy non-empty
/// `parsed_runs` or `for_each_repo: job` where at least one job repo has a non-empty `check`).
fn has_later_active_checks_step(ctx: &ExecCtx<'_>, current_step: &Step) -> bool {
    let Some(cur_idx) = ctx
        .plan
        .workflow
        .steps
        .iter()
        .position(|s| s.id == current_step.id)
    else {
        return false;
    };
    let any_job_repo_has_check = ctx
        .job_repos
        .iter()
        .any(|r| r.check.as_ref().is_some_and(|argv| !argv.is_empty()));
    ctx.plan.workflow.steps[cur_idx + 1..].iter().any(|later| {
        if later.id.as_str() != "checks" || later.run.is_none() {
            return false;
        }
        if ctx.plan.for_each_repo_check.contains(&later.id) {
            any_job_repo_has_check
        } else {
            ctx.plan
                .parsed_runs
                .get(&later.id)
                .is_some_and(|segs| !segs.is_empty())
        }
    })
}

fn find_recorded_session(
    sessions: &HashMap<(StepId, AgentKind), String>,
    step_id: &StepId,
) -> Option<ResumeRequest> {
    sessions
        .iter()
        .find(|((s, _), _)| s == step_id)
        .map(|((_, agent), sid)| ResumeRequest {
            agent: *agent,
            external_id: sid.clone(),
        })
}

fn resolve_step_budget(step: &Step, defaults: Option<&BudgetSpec>) -> StepBudget {
    let step_parts = BudgetParts {
        tokens: step.budget.as_ref().and_then(|b| b.tokens),
        turns: step.budget.as_ref().and_then(|b| b.turns),
        minutes: step.budget.as_ref().and_then(|b| b.minutes),
    };
    let default_parts = BudgetParts {
        tokens: defaults.and_then(|b| b.tokens),
        turns: defaults.and_then(|b| b.turns),
        minutes: defaults.and_then(|b| b.minutes),
    };
    StepBudget::resolve(step_parts, default_parts)
}

fn is_cancelled(deps: &JobDeps, job: &JobId, cancel: &CancellationToken) -> bool {
    cancel.is_cancelled() || check_cancel_control(&*deps.controls, job).unwrap_or(false)
}

fn emit_step_finished(
    ctx: &ExecCtx<'_>,
    step_id: &StepId,
    outcome: Outcome,
    exit_code: Option<i32>,
) {
    let _ = ctx.deps.sink.append(EventEnvelope {
        seq: None,
        ts_ms: now_ms(),
        profile: ctx.env.profile,
        project: ctx.env.project.id.clone(),
        job: Some(ctx.env.job.clone()),
        step: Some(step_id.clone()),
        event: Event::StepFinished { outcome, exit_code },
    });
}

fn fail_running_step(
    ctx: &mut ExecCtx<'_>,
    step_id: &StepId,
    code: ErrorCode,
    exit_code: Option<i32>,
    no_retry: bool,
) -> StepOutcome {
    if let Err(err) = emit_step_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        step_id,
        StepStatus::Running,
        StepStatus::Blocked,
    ) {
        return StepOutcome::Failed {
            code: err.code,
            from_waiting_approval: false,
            no_retry: true,
        };
    }
    emit_step_finished(ctx, step_id, Outcome::Failure(code), exit_code);
    ctx.eval_records.insert(
        step_id.clone(),
        StepEvalRecord {
            skipped: false,
            exit_code,
            ok: Some(false),
            status: Some(StepStatus::Blocked),
            json_out: None,
        },
    );
    StepOutcome::Failed {
        code,
        from_waiting_approval: false,
        no_retry,
    }
}

fn finish_blocked(
    ctx: &mut ExecCtx<'_>,
    failed_step: Option<&StepId>,
    code: ErrorCode,
    from_waiting_approval: bool,
) -> JobReport {
    let from_status = if from_waiting_approval {
        JobStatus::WaitingApproval
    } else {
        ctx.job_status
    };
    let _ = emit_job_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        from_status,
        JobStatus::Blocked,
    );
    ctx.job_status = JobStatus::Blocked;

    let ev = NotifyEvent {
        kind: NotifyKind::JobBlocked,
        profile: ctx.env.profile,
        project: ctx.env.project.id.clone(),
        workflow: ctx.plan.workflow.name.clone(),
        job: ctx.env.job.clone(),
        step: failed_step.cloned(),
        code: Some(code),
        approval_id: None,
        tokens_total: Some(ctx.total_usage.total),
        ticket: ctx.env.ticket.clone(),
    };
    let _ = send_notification(&*ctx.deps.notifier, &*ctx.deps.sink, &ev);

    JobReport {
        status: JobStatus::Blocked,
        failed_step: failed_step.cloned(),
        code: Some(code),
        usage: ctx.total_usage,
    }
}

fn finish_cancelled(
    ctx: &mut ExecCtx<'_>,
    step_id: Option<&StepId>,
    from_waiting_approval: bool,
) -> JobReport {
    if let Some(sid) = step_id {
        let step_from = if from_waiting_approval {
            StepStatus::WaitingApproval
        } else {
            StepStatus::Running
        };
        let _ = emit_step_status(
            &*ctx.deps.sink,
            ctx.env.profile,
            &ctx.env.project.id,
            &ctx.env.job,
            sid,
            step_from,
            StepStatus::Cancelled,
        );
        emit_step_finished(ctx, sid, Outcome::Failure(ErrorCode::Cancelled), None);
    }

    let job_from = if from_waiting_approval {
        JobStatus::WaitingApproval
    } else {
        ctx.job_status
    };
    let _ = emit_job_status(
        &*ctx.deps.sink,
        ctx.env.profile,
        &ctx.env.project.id,
        &ctx.env.job,
        job_from,
        JobStatus::Cancelled,
    );
    ctx.job_status = JobStatus::Cancelled;

    JobReport {
        status: JobStatus::Cancelled,
        failed_step: step_id.cloned(),
        code: Some(ErrorCode::Cancelled),
        usage: ctx.total_usage,
    }
}
