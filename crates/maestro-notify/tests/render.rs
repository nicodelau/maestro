use maestro_core::{
    approval_id, ErrorCode, JobId, NotifyEvent, NotifyKind, Profile, ProjectId, StepId,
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
        ticket: None,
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
fn render_includes_valid_ticket_key_only_and_never_in_test() {
    for kind in [
        NotifyKind::Fallback,
        NotifyKind::WaitingApproval,
        NotifyKind::JobBlocked,
        NotifyKind::JobDone,
    ] {
        let mut ev = sample_event(kind);
        ev.ticket = Some("PROJ-123".to_owned());

        for detail in [Detail::Minimal, Detail::Names] {
            let rendered = render(&ev, detail);
            assert!(
                rendered.body.contains("PROJ-123"),
                "expected ticket key in ({kind:?}, {detail:?}), got: {}",
                rendered.body
            );
            assert!(rendered.body.chars().count() <= MAX_BODY_CHARS);
        }
    }

    // NotifyKind::Test omits ticket key.
    let mut test_ev = sample_event(NotifyKind::Test);
    test_ev.ticket = Some("PROJ-123".to_owned());
    assert!(!render(&test_ev, Detail::Names).body.contains("PROJ-123"));

    // Invalid ticket text (e.g., accidental summary/description) is never rendered.
    let mut dirty_ev = sample_event(NotifyKind::JobDone);
    dirty_ev.ticket = Some("PROJ-123 Fix secret checkout bug".to_owned());
    let dirty_rendered = render(&dirty_ev, Detail::Minimal);
    assert!(!dirty_rendered.body.contains("Fix secret checkout bug"));
    assert!(!dirty_rendered.body.contains("PROJ-123"));
}
