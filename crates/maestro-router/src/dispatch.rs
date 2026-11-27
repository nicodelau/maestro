use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::{convert_legacy_write_rule, Adapter, AgyAdapter, ClaudeAdapter};
use maestro_core::{
    now_ms, AgentKind, ErrorCode, Event, EventEnvelope, EventSink, ExecutionResult, ExitStatusInfo,
    Notifier, NotifyEvent, NotifyKind, Outcome, Profile, RoleBackend, RoleReport, RoleRequest,
    TokenUsage,
};
use maestro_supervisor::{LlmPolicy, PermissionMode, StepReport, StepRun, Supervisor};
use tokio_util::sync::CancellationToken;

use crate::config::{validate_allowed_tool_for, Role, RouterConfig};
use crate::resolve::{candidates, next_candidate, ResolvedCandidate};

/// Dispatches `role:` steps through [`Supervisor`], applying per-role tool policies and
/// single-hop `QUOTA_EXHAUSTED` fallback with ntfy notification.
pub struct Dispatcher {
    cfg: RouterConfig,
    supervisor: Arc<Supervisor>,
    notifier: Arc<dyn Notifier>,
    sink: Arc<dyn EventSink>,
    profile: Profile,
}

impl Dispatcher {
    pub fn new(
        cfg: RouterConfig,
        supervisor: Arc<Supervisor>,
        notifier: Arc<dyn Notifier>,
        sink: Arc<dyn EventSink>,
        profile: Profile,
    ) -> Self {
        Self {
            cfg,
            supervisor,
            notifier,
            sink,
            profile,
        }
    }

    fn emit(&self, req: &RoleRequest, event: Event) {
        let _ = self.sink.append(EventEnvelope {
            seq: None,
            ts_ms: now_ms(),
            profile: self.profile,
            project: req.project.clone(),
            job: Some(req.job.clone()),
            step: Some(req.step.clone()),
            event,
        });
    }

    fn build_policy(&self, role: Role, req: &RoleRequest) -> maestro_core::Result<LlmPolicy> {
        let mut job_roots: Vec<PathBuf> = vec![req.cwd.clone()];
        for repo in &req.repos {
            if repo.in_job && repo.path != req.cwd {
                job_roots.push(repo.path.clone());
            }
        }

        let mut allowed_tools = self.cfg.tools.get(&role).cloned().unwrap_or_default();
        for extra in &req.extra_allowed_tools {
            let normalized = convert_legacy_write_rule(extra, &req.cwd);
            validate_allowed_tool_for(&normalized, &job_roots)?;
            if !allowed_tools.iter().any(|t| t == &normalized) {
                allowed_tools.push(normalized);
            }
        }

        Ok(LlmPolicy {
            allowed_tools,
            permission_mode: PermissionMode::Default,
            max_turns: req.budget.turns,
            budget_tokens: req.budget.tokens,
            budget_turns: req.budget.turns,
        })
    }

    async fn run_candidate(
        &self,
        cand: &ResolvedCandidate,
        req: &RoleRequest,
        prompt: String,
        resume: Option<String>,
        policy: LlmPolicy,
        cancel: CancellationToken,
    ) -> StepReport {
        let model_slug = cand.slug.clone().unwrap_or_default();
        let adapter: Arc<dyn Adapter> = match cand.agent {
            AgentKind::Claude => Arc::new(ClaudeAdapter),
            AgentKind::Agy => Arc::new(AgyAdapter),
            AgentKind::Grok => {
                let message = if self.cfg.grok.enabled {
                    "grok adapter is not implemented in Phase 2"
                } else {
                    "grok adapter is disabled (grok.enabled = false)"
                };
                return StepReport {
                    result: failure_result(
                        AgentKind::Grok,
                        ErrorCode::AdapterUnsupported,
                        message.to_owned(),
                    ),
                    turns: None,
                    budget_exceeded: false,
                };
            }
        };

        let step_run = StepRun {
            project: req.project.clone(),
            job: req.job.clone(),
            step: req.step.clone(),
            adapter,
            prompt,
            model_slug,
            resume,
            mcp_servers: req.mcp.clone(),
            timeout: Duration::from_secs(u64::from(req.budget.minutes).saturating_mul(60)),
            cwd: req.cwd.clone(),
            repos: req.repos.clone(),
        };

        self.supervisor
            .run_step_with(step_run, policy, cancel)
            .await
    }
}

#[async_trait]
impl RoleBackend for Dispatcher {
    async fn run_role(&self, req: RoleRequest, cancel: CancellationToken) -> RoleReport {
        let role = match req.role.parse::<Role>() {
            Ok(r) => r,
            Err(err) => {
                return RoleReport {
                    result: failure_result(
                        AgentKind::Claude,
                        ErrorCode::AdapterUnsupported,
                        err.message,
                    ),
                    agent: AgentKind::Claude,
                    model_slug: String::new(),
                    turns: None,
                    fell_back: false,
                };
            }
        };

        let resolved = match candidates(&self.cfg, role) {
            Ok(list) => list,
            Err(err) => {
                return RoleReport {
                    result: failure_result(AgentKind::Claude, err.code, err.message),
                    agent: AgentKind::Claude,
                    model_slug: String::new(),
                    turns: None,
                    fell_back: false,
                };
            }
        };

        let cand0 = &resolved[0];
        let model0 = cand0.slug.clone().unwrap_or_default();

        if cand0.agent == AgentKind::Grok && !self.cfg.grok.enabled {
            return RoleReport {
                result: failure_result(
                    AgentKind::Grok,
                    ErrorCode::AdapterUnsupported,
                    "grok adapter is disabled (grok.enabled = false)".to_owned(),
                ),
                agent: AgentKind::Grok,
                model_slug: model0,
                turns: None,
                fell_back: false,
            };
        }

        let policy = match self.build_policy(role, &req) {
            Ok(p) => p,
            Err(err) => {
                return RoleReport {
                    result: failure_result(cand0.agent, ErrorCode::PolicyDenied, err.message),
                    agent: cand0.agent,
                    model_slug: model0,
                    turns: None,
                    fell_back: false,
                };
            }
        };

        let resume0 = req
            .resume
            .as_ref()
            .filter(|r| r.agent == cand0.agent)
            .map(|r| r.external_id.clone());

        let report0 = self
            .run_candidate(
                cand0,
                &req,
                req.prompt.clone(),
                resume0,
                policy.clone(),
                cancel.clone(),
            )
            .await;

        let Some(err_code) = report0.result.error_code() else {
            return RoleReport {
                result: report0.result,
                agent: cand0.agent,
                model_slug: model0,
                turns: report0.turns,
                fell_back: false,
            };
        };

        let Some(next_idx) = next_candidate(&self.cfg, role, 0, err_code) else {
            return RoleReport {
                result: report0.result,
                agent: cand0.agent,
                model_slug: model0,
                turns: report0.turns,
                fell_back: false,
            };
        };

        let cand1 = &resolved[next_idx];
        let model1 = cand1.slug.clone().unwrap_or_default();

        if cand1.agent == AgentKind::Grok && !self.cfg.grok.enabled {
            return RoleReport {
                result: report0.result,
                agent: cand0.agent,
                model_slug: model0,
                turns: report0.turns,
                fell_back: false,
            };
        }

        self.emit(
            &req,
            Event::FallbackTriggered {
                from: cand0.agent,
                from_model: model0.clone(),
                to: cand1.agent,
                to_model: model1.clone(),
                code: err_code,
            },
        );

        let notify_ev = NotifyEvent {
            kind: NotifyKind::Fallback,
            profile: self.profile,
            project: req.project.clone(),
            workflow: req.workflow.clone(),
            job: req.job.clone(),
            step: Some(req.step.clone()),
            code: Some(err_code),
            approval_id: None,
            tokens_total: None,
            ticket: None,
        };
        match self.notifier.notify(&notify_ev) {
            Ok(()) => {
                self.emit(
                    &req,
                    Event::NotificationSent {
                        kind: NotifyKind::Fallback,
                        delivered: true,
                    },
                );
            }
            Err(err) => {
                self.emit(
                    &req,
                    Event::NotificationSent {
                        kind: NotifyKind::Fallback,
                        delivered: false,
                    },
                );
                self.emit(
                    &req,
                    Event::Warning {
                        code: ErrorCode::Network,
                        message: format!("fallback notification failed: {err}"),
                    },
                );
            }
        }

        let fallback_prompt = build_fallback_prompt(
            &req.prompt,
            &req.checkpoint,
            &req,
            cand0.agent,
            &model0,
            err_code,
        );

        let report1 = self
            .run_candidate(cand1, &req, fallback_prompt, None, policy, cancel)
            .await;

        RoleReport {
            result: report1.result,
            agent: cand1.agent,
            model_slug: model1,
            turns: report1.turns,
            fell_back: true,
        }
    }
}

fn build_fallback_prompt(
    original_prompt: &str,
    checkpoint_path: &Path,
    req: &RoleRequest,
    from_agent: AgentKind,
    from_model: &str,
    code: ErrorCode,
) -> String {
    let previous = serde_json::json!({
        "agent": from_agent.as_str(),
        "model": from_model,
        "code": code.as_str(),
    });

    let checkpoint_json = match fs::read_to_string(checkpoint_path) {
        Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(mut val) => {
                if let Some(obj) = val.as_object_mut() {
                    obj.insert("previous".to_owned(), previous);
                }
                serde_json::to_string_pretty(&val).unwrap_or(raw)
            }
            Err(_) => raw,
        },
        Err(_) => {
            let fallback_val = serde_json::json!({
                "version": 1,
                "job": req.job.as_str(),
                "step": req.step.as_str(),
                "role": req.role,
                "attempt": req.attempt,
                "previous": previous,
            });
            serde_json::to_string_pretty(&fallback_val).unwrap_or_default()
        }
    };

    format!("{original_prompt}\n\n[FALLBACK CHECKPOINT]\n{checkpoint_json}\n")
}

fn failure_result(agent: AgentKind, code: ErrorCode, detail: String) -> ExecutionResult {
    ExecutionResult {
        agent,
        outcome: Outcome::Failure(code),
        exit: ExitStatusInfo::default(),
        model_reported: None,
        external_session_id: None,
        permission_mode: None,
        response_text: None,
        usage: TokenUsage::default(),
        quota: None,
        permission_denials: Vec::new(),
        denied_tool_rules: Vec::new(),
        list_price_equivalent_usd: None,
        duration_ms: 0,
        stderr_tail: String::new(),
        error_detail: Some(detail),
    }
}
