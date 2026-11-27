use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use maestro_adapters::{Adapter, AgentEvent, Invocation};
use maestro_core::{
    countable_tokens, now_ms, sanitize_step_detail, sha256_hex, AgentKind, ErrorCode, Event,
    EventEnvelope, EventSink, ExecutionResult, ExitStatusInfo, JobId, MaestroError, Outcome,
    ProfileGuard, ProjectId, SessionRegistry, StepId, TokenUsage,
};
use tokio_util::sync::CancellationToken;

use crate::executor::Executor;
use crate::guard::pre_spawn_check;
use crate::mcp::{write_step_mcp_config, McpCatalog};
use crate::permits::{AgyPermit, AgyPermits, ClaudePermit, ClaudePermits};
use crate::policy::{LlmPolicy, StepReport};
use crate::slots::{ProcessSlots, SlotGuard};

const MAX_ACTIVITY_LOG_LINES: usize = 200;

/// Computes the hard deadline for a step: `agy` adds `agy_grace` to `--print-timeout`.
pub fn effective_hard_timeout(
    agent: AgentKind,
    requested: Duration,
    agy_grace: Duration,
) -> Duration {
    match agent {
        AgentKind::Agy => requested.saturating_add(agy_grace),
        AgentKind::Claude | AgentKind::Grok => requested,
    }
}

/// Configuration knobs for [`Supervisor`].
#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub grace: Duration,
    pub agy_print_timeout_grace: Duration,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            grace: Duration::from_secs(5),
            agy_print_timeout_grace: Duration::from_secs(10),
        }
    }
}

/// Input parameters for executing a single LLM step under supervision.
#[derive(Clone)]
pub struct StepRun {
    pub project: ProjectId,
    pub job: JobId,
    pub step: StepId,
    pub adapter: Arc<dyn Adapter>,
    pub prompt: String,
    pub model_slug: String,
    pub resume: Option<String>,
    pub mcp_servers: Vec<String>,
    pub timeout: Duration,
    pub cwd: PathBuf,
}

/// Coordinates permits, pre-spawn policy checks, MCP files, streaming, timeouts, and event logging.
pub struct Supervisor {
    executor: Arc<dyn Executor>,
    sink: Arc<dyn EventSink>,
    sessions: Arc<dyn SessionRegistry>,
    guard: ProfileGuard,
    agy_permits: Arc<AgyPermits>,
    claude_permits: Arc<ClaudePermits>,
    slots: Option<Arc<ProcessSlots>>,
    mcp_catalog: McpCatalog,
    state_dir: PathBuf,
    grace: Duration,
    agy_print_timeout_grace: Duration,
}

impl Supervisor {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        executor: Arc<dyn Executor>,
        sink: Arc<dyn EventSink>,
        sessions: Arc<dyn SessionRegistry>,
        guard: ProfileGuard,
        agy_permits: Arc<AgyPermits>,
        claude_permits: Arc<ClaudePermits>,
        mcp_catalog: McpCatalog,
        state_dir: PathBuf,
        config: SupervisorConfig,
    ) -> Self {
        Self {
            executor,
            sink,
            sessions,
            guard,
            agy_permits,
            claude_permits,
            slots: None,
            mcp_catalog,
            state_dir,
            grace: config.grace,
            agy_print_timeout_grace: config.agy_print_timeout_grace,
        }
    }

    /// Attaches cross-process [`ProcessSlots`] lock enforcement to this supervisor.
    pub fn with_slots(mut self, slots: Arc<ProcessSlots>) -> Self {
        self.slots = Some(slots);
        self
    }

    /// Runs a single step with default Phase 1 policy (compatibility wrapper over [`Self::run_step_with`]).
    pub async fn run_step(&self, req: StepRun, cancel: CancellationToken) -> ExecutionResult {
        self.run_step_with(req, LlmPolicy::default(), cancel)
            .await
            .result
    }

    /// Runs a single step under [`LlmPolicy`], enforcing permits, slots, guards, budgets, and cancellation.
    pub async fn run_step_with(
        &self,
        req: StepRun,
        policy: LlmPolicy,
        cancel: CancellationToken,
    ) -> StepReport {
        let start = Instant::now();
        let agent = req.adapter.kind();
        let mut append_error: Option<MaestroError> = None;

        let _permit = match self.acquire_permit(agent, &req.project, &cancel).await {
            Ok(p) => p,
            Err(err) => {
                let exit = if err.code == ErrorCode::Cancelled {
                    ExitStatusInfo::cancelled()
                } else {
                    ExitStatusInfo::default()
                };
                return self.pre_spawn_report(&req, agent, err, exit, start);
            }
        };

        let _slot = match self.acquire_slot(agent, &req.project, &cancel).await {
            Ok(s) => s,
            Err(err) => {
                let exit = if err.code == ErrorCode::Cancelled {
                    ExitStatusInfo::cancelled()
                } else {
                    ExitStatusInfo::default()
                };
                return self.pre_spawn_report(&req, agent, err, exit, start);
            }
        };

        let mcp_config = match agent {
            AgentKind::Claude => match write_step_mcp_config(
                &self.state_dir,
                &req.job,
                &req.step,
                &self.mcp_catalog,
                &req.mcp_servers,
                &self.guard,
            ) {
                Ok(path) => Some(path),
                Err(err) => {
                    return self.pre_spawn_report(
                        &req,
                        agent,
                        err,
                        ExitStatusInfo::default(),
                        start,
                    );
                }
            },
            AgentKind::Agy => {
                if !req.mcp_servers.is_empty() {
                    self.record_emit_error(
                        &req,
                        Event::Warning {
                            code: ErrorCode::PolicyDenied,
                            message: "mcp servers declared on agy step; agy ignores --mcp-config"
                                .to_owned(),
                        },
                        &mut append_error,
                    );
                }
                None
            }
            AgentKind::Grok => {
                return self.pre_spawn_report(
                    &req,
                    agent,
                    MaestroError::new(
                        ErrorCode::AdapterUnsupported,
                        "grok adapter is not supported",
                    ),
                    ExitStatusInfo::default(),
                    start,
                );
            }
        };

        let (max_turns, allowed_tools, permission_mode) = match agent {
            AgentKind::Claude => (
                policy.max_turns,
                policy.allowed_tools.as_slice(),
                Some(policy.permission_mode.as_str()),
            ),
            AgentKind::Agy | AgentKind::Grok => (None, &[][..], None),
        };

        let inv = Invocation {
            prompt: &req.prompt,
            model_slug: &req.model_slug,
            max_turns,
            timeout: req.timeout,
            resume: req.resume.as_deref(),
            mcp_config: mcp_config.as_deref(),
            allowed_tools,
            permission_mode,
            cwd: &req.cwd,
        };

        let mut spec = match req.adapter.build_command(&inv, self.sessions.as_ref()) {
            Ok(spec) => spec,
            Err(err) => {
                return self.pre_spawn_report(&req, agent, err, ExitStatusInfo::default(), start);
            }
        };

        spec.hard_timeout =
            effective_hard_timeout(agent, req.timeout, self.agy_print_timeout_grace);

        if let Err(err) = pre_spawn_check(&self.guard, agent, &spec) {
            return self.pre_spawn_report(&req, agent, err, ExitStatusInfo::default(), start);
        }

        let mut proc = match self.executor.spawn(&spec).await {
            Ok(p) => p,
            Err(err) => {
                return self.pre_spawn_report(&req, agent, err, ExitStatusInfo::default(), start);
            }
        };

        let pid = proc.pid();
        let pgid = proc.pgid();

        let logged_args = redact_allowed_tools_args(&spec.args);
        let argv = maestro_core::RedactedArgv::new(
            &logged_args,
            spec.prompt_arg_index,
            spec.stdin.as_deref(),
        );
        if let Err(err) = self.emit(
            &req,
            Event::ProcessSpawned {
                agent,
                pid,
                pgid,
                argv,
            },
        ) {
            let exit = proc.terminate(self.grace).await;
            let stderr_tail = proc.stderr_tail();
            let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
            let outcome = Outcome::Failure(ErrorCode::StoreError);
            let error_msg = format!("failed to append ProcessSpawned event: {err}");
            let _ = self.emit(
                &req,
                Event::StepFinished {
                    outcome,
                    exit_code: exit.code,
                    detail: sanitize_step_detail(&error_msg),
                },
            );
            return StepReport {
                result: ExecutionResult {
                    agent,
                    outcome,
                    exit,
                    model_reported: None,
                    external_session_id: None,
                    permission_mode: None,
                    response_text: None,
                    usage: TokenUsage::default(),
                    quota: None,
                    permission_denials: Vec::new(),
                    denied_tool_rules: Vec::new(),
                    list_price_equivalent_usd: None,
                    duration_ms,
                    stderr_tail,
                    error_detail: Some(error_msg),
                },
                turns: None,
                budget_exceeded: false,
            };
        }

        let mut parser = req.adapter.new_parser(&req.model_slug);
        let deadline = tokio::time::sleep(spec.hard_timeout);
        tokio::pin!(deadline);

        let mut timed_out = false;
        let mut cancelled = false;
        let mut paid_api_detected = false;
        let mut budget_exceeded = false;
        let mut billable_used: u64 = 0;
        let mut observed_turns: Option<u32> = None;
        let mut activity_log_lines: usize = 0;

        loop {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                _ = &mut deadline => {
                    timed_out = true;
                    break;
                }
                maybe_line = proc.next_stdout_line() => {
                    match maybe_line {
                        Some(line) => {
                            let events = parser.feed_line(&line);
                            for ev in events {
                                match ev {
                                    AgentEvent::Init {
                                        model,
                                        external_session_id,
                                        permission_mode,
                                        api_key_source,
                                    } => {
                                        self.record_emit_error(
                                            &req,
                                            Event::AgentInit {
                                                agent,
                                                model,
                                                external_session_id,
                                                permission_mode,
                                            },
                                            &mut append_error,
                                        );
                                        if agent == AgentKind::Claude {
                                            if let Some(ref src) = api_key_source {
                                                if src != "none" {
                                                    paid_api_detected = true;
                                                }
                                            }
                                        }
                                    }
                                    AgentEvent::TextDelta(_) => {}
                                    AgentEvent::Activity(text) => {
                                        if activity_log_lines < MAX_ACTIVITY_LOG_LINES {
                                            activity_log_lines += 1;
                                            self.record_emit_error(
                                                &req,
                                                Event::log_line(Some(agent), text),
                                                &mut append_error,
                                            );
                                        }
                                    }
                                    AgentEvent::Turns(turns) => {
                                        observed_turns = Some(turns);
                                    }
                                    AgentEvent::Usage(usage) => {
                                        self.record_emit_error(
                                            &req,
                                            Event::TokenUsage { agent, usage },
                                            &mut append_error,
                                        );
                                        billable_used =
                                            billable_used.saturating_add(countable_tokens(&usage));
                                        if policy
                                            .budget_tokens
                                            .is_some_and(|limit| billable_used > limit)
                                        {
                                            budget_exceeded = true;
                                        }
                                    }
                                    AgentEvent::Quota(quota) => {
                                        self.record_emit_error(
                                            &req,
                                            Event::QuotaObserved { agent, quota },
                                            &mut append_error,
                                        );
                                    }
                                    AgentEvent::Finished => {}
                                }
                            }
                            if paid_api_detected || budget_exceeded {
                                break;
                            }
                        }
                        None => break,
                    }
                }
            }
        }

        let exit = if timed_out {
            let mut info = proc.terminate(self.grace).await;
            info.timed_out = true;
            info
        } else if cancelled {
            let mut info = proc.terminate(self.grace).await;
            info.cancelled = true;
            info
        } else if paid_api_detected || budget_exceeded {
            proc.terminate(self.grace).await
        } else {
            proc.wait().await
        };

        self.record_emit_error(&req, Event::ProcessExited { pid, exit }, &mut append_error);

        let stderr_tail = proc.stderr_tail();
        let duration_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut result = parser.finish(exit, &stderr_tail, duration_ms);

        if timed_out {
            result.outcome = Outcome::Failure(ErrorCode::Timeout);
            result.error_detail = Some(format!(
                "step timed out after {}ms",
                spec.hard_timeout.as_millis()
            ));
        } else if cancelled {
            result.outcome = Outcome::Failure(ErrorCode::Cancelled);
            result.error_detail = Some("step cancelled".to_owned());
        } else if budget_exceeded {
            result.outcome = Outcome::Failure(ErrorCode::BudgetExceeded);
            let limit = policy.budget_tokens.unwrap_or(0);
            result.error_detail = Some(format!(
                "step exceeded token budget: {billable_used} > {limit}"
            ));
        } else if !paid_api_detected {
            if let Some((limit, turns)) = policy.budget_turns.zip(observed_turns) {
                if turns > limit {
                    budget_exceeded = true;
                    result.outcome = Outcome::Failure(ErrorCode::BudgetExceeded);
                    result.error_detail =
                        Some(format!("step exceeded turns budget: {turns} > {limit}"));
                }
            }
        }

        if !result.permission_denials.is_empty() {
            self.record_emit_error(
                &req,
                Event::PermissionDenied {
                    agent,
                    tools: result.permission_denials.clone(),
                },
                &mut append_error,
            );
        }

        if let Some(err) = append_error.take() {
            apply_store_error(&mut result, err);
        }

        let step_finished_outcome = if is_agy_command_only_success(&result) {
            Outcome::Success
        } else {
            result.outcome
        };
        let step_finished_detail = if step_finished_outcome.is_success() {
            None
        } else {
            result
                .error_detail
                .as_deref()
                .and_then(sanitize_step_detail)
        };
        if let Err(err) = self.emit(
            &req,
            Event::StepFinished {
                outcome: step_finished_outcome,
                exit_code: result.exit.code,
                detail: step_finished_detail,
            },
        ) {
            apply_store_error(&mut result, err);
        }

        let recordable_outcome = result.is_success()
            || (result.error_code() == Some(ErrorCode::PolicyDenied)
                && !result.permission_denials.is_empty());
        if recordable_outcome && !budget_exceeded {
            let record_err = result.external_session_id.as_deref().and_then(|ext_id| {
                let model = result.model_reported.as_deref().unwrap_or(&req.model_slug);
                self.sessions
                    .record(agent, ext_id, &req.project, &req.job, &req.step, model)
                    .err()
            });
            if let Some(err) = record_err {
                if let Err(emit_err) = self.emit(
                    &req,
                    Event::Warning {
                        code: err.code,
                        message: err.message,
                    },
                ) {
                    apply_store_error(&mut result, emit_err);
                }
            }
        }

        StepReport {
            result,
            turns: observed_turns,
            budget_exceeded,
        }
    }

    async fn acquire_slot(
        &self,
        agent: AgentKind,
        project: &ProjectId,
        cancel: &CancellationToken,
    ) -> maestro_core::Result<Option<SlotGuard>> {
        match &self.slots {
            Some(slots) => slots.acquire(agent, project, cancel).await.map(Some),
            None => Ok(None),
        }
    }

    fn pre_spawn_report(
        &self,
        req: &StepRun,
        agent: AgentKind,
        err: MaestroError,
        exit: ExitStatusInfo,
        start: Instant,
    ) -> StepReport {
        StepReport {
            result: self.finish_pre_spawn_error(req, agent, err, exit, start),
            turns: None,
            budget_exceeded: false,
        }
    }

    async fn acquire_permit(
        &self,
        agent: AgentKind,
        project: &ProjectId,
        cancel: &CancellationToken,
    ) -> maestro_core::Result<PermitGuard> {
        match agent {
            AgentKind::Agy => {
                let p = self.agy_permits.acquire(project, cancel).await?;
                Ok(PermitGuard::Agy { _permit: p })
            }
            AgentKind::Claude => {
                let p = self.claude_permits.acquire(cancel).await?;
                Ok(PermitGuard::Claude { _permit: p })
            }
            AgentKind::Grok => Err(MaestroError::new(
                ErrorCode::AdapterUnsupported,
                "grok adapter is not supported in phase 1",
            )),
        }
    }

    fn finish_pre_spawn_error(
        &self,
        req: &StepRun,
        agent: AgentKind,
        err: MaestroError,
        exit: ExitStatusInfo,
        start: Instant,
    ) -> ExecutionResult {
        let outcome = Outcome::Failure(err.code);
        let mut error_detail = err.message;
        if let Err(append_err) = self.emit(
            req,
            Event::StepFinished {
                outcome,
                exit_code: exit.code,
                detail: sanitize_step_detail(&error_detail),
            },
        ) {
            error_detail = format!("{error_detail}; event store append failed: {append_err}");
        }
        ExecutionResult {
            agent,
            outcome,
            exit,
            model_reported: None,
            external_session_id: None,
            permission_mode: None,
            response_text: None,
            usage: TokenUsage::default(),
            quota: None,
            permission_denials: Vec::new(),
            denied_tool_rules: Vec::new(),
            list_price_equivalent_usd: None,
            duration_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            stderr_tail: String::new(),
            error_detail: Some(error_detail),
        }
    }

    fn emit(&self, req: &StepRun, event: Event) -> maestro_core::Result<i64> {
        let envelope = EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: self.guard.profile(),
            project: req.project.clone(),
            job: Some(req.job.clone()),
            step: Some(req.step.clone()),
            event,
        };
        self.sink.append(envelope)
    }

    fn record_emit_error(
        &self,
        req: &StepRun,
        event: Event,
        append_error: &mut Option<MaestroError>,
    ) {
        if let Err(err) = self.emit(req, event) {
            append_error.get_or_insert(err);
        }
    }
}

fn redact_allowed_tools_args(args: &[String]) -> Vec<String> {
    let mut out = args.to_vec();
    let mut i = 0;
    while i < out.len() {
        if out[i] == "--allowedTools" {
            if let Some(val) = out.get_mut(i + 1) {
                *val = redact_allowed_tools_list(val);
                i += 2;
                continue;
            }
        } else if let Some(val) = out[i].strip_prefix("--allowedTools=") {
            let redacted = format!("--allowedTools={}", redact_allowed_tools_list(val));
            out[i] = redacted;
        }
        i += 1;
    }
    out
}

fn redact_allowed_tools_list(raw: &str) -> String {
    raw.split(',')
        .map(redact_allowed_tool_entry)
        .collect::<Vec<_>>()
        .join(",")
}

fn redact_allowed_tool_entry(entry: &str) -> String {
    if let Some((name, rest)) = entry.split_once('(') {
        if let Some(spec) = rest.strip_suffix(')') {
            let digest = sha256_hex(spec);
            let short = digest.get(..8).unwrap_or(&digest);
            return format!("{name}(<sha256:{short}>)");
        }
    }
    entry.to_owned()
}

fn is_agy_command_only_success(result: &ExecutionResult) -> bool {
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
    result.permission_denials.iter().all(|d| {
        let trimmed = d.trim();
        trimmed == "command" || trimmed.starts_with("command (") || trimmed.starts_with("command(")
    })
}

fn apply_store_error(result: &mut ExecutionResult, err: MaestroError) {
    let note = format!("event store append failed: {err}");
    if result.is_success() {
        result.outcome = Outcome::Failure(ErrorCode::StoreError);
        result.error_detail = Some(note);
    } else {
        result.error_detail = Some(match result.error_detail.take() {
            Some(existing) => format!("{existing}; {note}"),
            None => note,
        });
    }
}

/// Holds an acquired concurrency permit for RAII release on drop.
enum PermitGuard {
    Agy { _permit: AgyPermit },
    Claude { _permit: ClaudePermit },
}
