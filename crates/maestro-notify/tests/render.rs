use maestro_core::{
    approval_id, block_reason_es, ErrorCode, JobId, NotifyEvent, NotifyKind, Profile, ProjectId,
    StepId,
};
use maestro_notify::{render, Detail, MAX_BODY_CHARS};

fn sample_event(kind: NotifyKind) -> NotifyEvent {
    let job = JobId::new("j20261126-081500-3fa9").unwrap();
    let step = StepId::new("summarize").unwrap();
    NotifyEvent {
        kind,
        profile: Profile::Work,
        project: ProjectId::new("secret-project-name").unwrap(),
        workflow: "secret-workflow-name".to_string(),
        job: job.clone(),
        step: Some(step.clone()),
        code: Some(ErrorCode::QuotaExhausted),
        approval_id: Some(approval_id(&job, &step, 1)),
        tokens_total: Some(12_345),
        reason: None,
    }
}

#[test]
fn render_uses_only_typed_fields_max_200_chars() {
    let mut ev = sample_event(NotifyKind::JobBlocked);
    ev.workflow = "a".repeat(300);
    ev.code = Some(ErrorCode::PolicyDenied);

    let rendered = render(&ev, Detail::Names);
    assert_eq!(rendered.title, "maestro - work");
    assert!(
        rendered.body.chars().count() <= MAX_BODY_CHARS,
        "body exceeded {} chars: {}",
        MAX_BODY_CHARS,
        rendered.body.chars().count()
    );
    assert!(rendered.body.contains("POLICY_DENIED"));
    assert!(rendered.body.contains("summarize"));
}

#[test]
fn minimal_detail_omits_project_and_workflow() {
    for kind in [
        NotifyKind::Fallback,
        NotifyKind::WaitingApproval,
        NotifyKind::JobBlocked,
        NotifyKind::JobDone,
        NotifyKind::Test,
    ] {
        let ev = sample_event(kind);
        let minimal = render(&ev, Detail::Minimal);
        assert!(
            !minimal.body.contains("secret-project-name"),
            "minimal body for {kind:?} leaked project: {}",
            minimal.body
        );
        assert!(
            !minimal.body.contains("secret-workflow-name"),
            "minimal body for {kind:?} leaked workflow: {}",
            minimal.body
        );
        assert!(!minimal.title.contains("secret-project-name"));
        assert!(!minimal.title.contains("secret-workflow-name"));
    }

    let done_names = render(&sample_event(NotifyKind::JobDone), Detail::Names);
    assert!(done_names.body.contains("secret-project-name"));
    assert!(done_names.body.contains("secret-workflow-name"));

    let test_names = render(&sample_event(NotifyKind::Test), Detail::Names);
    assert!(!test_names.body.contains("secret-project-name"));
    assert!(!test_names.body.contains("secret-workflow-name"));
}

#[test]
fn priority_and_tags_per_kind() {
    let fallback = render(&sample_event(NotifyKind::Fallback), Detail::Minimal);
    assert_eq!(fallback.priority, "high");
    assert!(!fallback.tags.is_empty());

    let approval = render(&sample_event(NotifyKind::WaitingApproval), Detail::Minimal);
    assert_eq!(approval.priority, "high");
    assert!(!approval.tags.is_empty());

    let blocked = render(&sample_event(NotifyKind::JobBlocked), Detail::Minimal);
    assert_eq!(blocked.priority, "high");
    assert!(!blocked.tags.is_empty());

    let done = render(&sample_event(NotifyKind::JobDone), Detail::Minimal);
    assert_eq!(done.priority, "low");
    assert!(!done.tags.is_empty());

    let test = render(&sample_event(NotifyKind::Test), Detail::Minimal);
    assert_eq!(test.priority, "default");
    assert!(!test.tags.is_empty());
}

#[test]
fn rendered_header_values_are_ascii() {
    for profile in [Profile::Work, Profile::Personal] {
        for &kind in NotifyKind::ALL {
            for detail in [Detail::Minimal, Detail::Names] {
                let mut ev = sample_event(kind);
                ev.profile = profile;
                ev.workflow = "revisión-diaria-🚀".to_string();
                ev.approval_id = Some("aprobación-1".to_string());

                let rendered = render(&ev, detail);
                for (name, value) in rendered.headers() {
                    assert!(
                        name.is_ascii() && !name.bytes().any(|b| b.is_ascii_control()),
                        "header name '{name}' for ({profile}, {kind:?}, {detail:?}) must be printable ASCII"
                    );
                    assert!(
                        value.is_ascii() && !value.bytes().any(|b| b.is_ascii_control()),
                        "header '{name}: {value}' for ({profile}, {kind:?}, {detail:?}) must be printable ASCII"
                    );
                }
            }
        }
    }
}

#[test]
fn job_blocked_renders_reason_and_never_includes_free_agent_text() {
    let mut ev = sample_event(NotifyKind::JobBlocked);
    ev.step = Some(StepId::new("plan").unwrap());
    ev.code = Some(ErrorCode::BudgetExceeded);
    ev.reason = Some(block_reason_es(
        ErrorCode::BudgetExceeded,
        Some("step exceeded turns budget: 11 > 10"),
    ));

    let minimal = render(&ev, Detail::Minimal);
    assert_eq!(
        minimal.body,
        "job j20261126-081500-3fa9 bloqueado en plan: presupuesto excedido (turnos 11 > 10)"
    );

    // Free agent text in detail must never appear in rendered ntfy body.
    let mut free_ev = sample_event(NotifyKind::JobBlocked);
    free_ev.step = Some(StepId::new("plan").unwrap());
    free_ev.code = Some(ErrorCode::PolicyDenied);
    free_ev.reason = Some(block_reason_es(
        ErrorCode::PolicyDenied,
        Some("AGENT_FREE_TEXT_SECRET_PROMPT_42"),
    ));
    let rendered_free = render(&free_ev, Detail::Minimal);
    assert_eq!(
        rendered_free.body,
        "job j20261126-081500-3fa9 bloqueado en plan: permiso denegado"
    );
    assert!(!rendered_free
        .body
        .contains("AGENT_FREE_TEXT_SECRET_PROMPT_42"));

    // Without reason, falls back to the ErrorCode string.
    let mut fallback_ev = sample_event(NotifyKind::JobBlocked);
    fallback_ev.step = Some(StepId::new("plan").unwrap());
    fallback_ev.code = Some(ErrorCode::BudgetExceeded);
    fallback_ev.reason = None;
    let rendered_fb = render(&fallback_ev, Detail::Minimal);
    assert_eq!(
        rendered_fb.body,
        "job j20261126-081500-3fa9 bloqueado en plan: BUDGET_EXCEEDED"
    );
}
