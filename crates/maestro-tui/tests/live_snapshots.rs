use std::sync::Arc;

use maestro_core::{
    sha256_hex, AgentKind, ErrorCode, Event, EventEnvelope, JobId, JobStatus, Outcome, Profile,
    ProjectConfig, ProjectId, QuotaSnapshot, SkipReason, StepId, StepStatus, TokenUsage,
};
use maestro_tui::{App, ArtifactPreview, ProjectView, ResolvedTheme, Session};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::Terminal;

fn buffer_text(buf: &Buffer) -> String {
    let mut lines = Vec::with_capacity(usize::from(buf.area.height));
    for y in 0..buf.area.height {
        let mut row = String::with_capacity(usize::from(buf.area.width));
        for x in 0..buf.area.width {
            let sym = buf[(x, y)].symbol();
            if !sym.is_empty() {
                row.push_str(sym);
            }
        }
        lines.push(row);
    }
    lines.join("\n")
}

fn make_project(id: &str, budget: Option<u64>) -> ProjectConfig {
    let mut yaml = format!(
        "id: {id}\nname: {id}\nprofile: personal\nrepo: ~/Projects/{id}\nworkflows: [hello-e2e]\n"
    );
    if let Some(tokens_per_day) = budget {
        yaml.push_str(&format!("budget:\n  tokens_per_day: {tokens_per_day}\n"));
    }
    ProjectConfig::from_yaml(&yaml).unwrap()
}

fn make_env(
    seq: i64,
    ts_ms: i64,
    project: &ProjectId,
    job: Option<&JobId>,
    step: Option<&StepId>,
    event: Event,
) -> EventEnvelope {
    EventEnvelope {
        seq: Some(seq),
        ts_ms,
        profile: Profile::Personal,
        project: project.clone(),
        job: job.cloned(),
        step: step.cloned(),
        event,
    }
}

fn live_app(cfg: ProjectConfig, events: &[EventEnvelope]) -> App {
    let id = cfg.id.clone();
    let session = Session::default_for(Profile::Personal, std::slice::from_ref(&id));
    let theme = ResolvedTheme::for_profile_default(Profile::Personal).raw;
    let mut app = App::new(
        Profile::Personal,
        theme,
        session,
        vec![(cfg, ProjectView::for_project(id.clone()))],
    );
    app.apply_events(&id, events);
    app
}

fn render_app(app: &App) -> Buffer {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().buffer().clone()
}

struct FakePreview {
    lines: Vec<String>,
}

impl ArtifactPreview for FakePreview {
    fn preview(&self, _job: &JobId, _rel_path: &str, max_lines: usize) -> Option<Vec<String>> {
        Some(self.lines.iter().take(max_lines).cloned().collect())
    }
}

#[test]
fn snapshot_live_workflow_step_states() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j20261126-081500-3fa9").unwrap();
    let s1 = StepId::new("status").unwrap();
    let s2 = StepId::new("summarize").unwrap();
    let s3 = StepId::new("optional").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            None,
            Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&s1),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ),
        make_env(
            4,
            1_795_680_003_000,
            &p,
            Some(&job),
            Some(&s1),
            Event::StepStatusChanged {
                from: StepStatus::Running,
                to: StepStatus::Done,
            },
        ),
        make_env(
            5,
            1_795_680_004_000,
            &p,
            Some(&job),
            Some(&s2),
            Event::StepStatusChanged {
                from: StepStatus::Queued,
                to: StepStatus::Running,
            },
        ),
        make_env(
            6,
            1_795_680_005_000,
            &p,
            Some(&job),
            Some(&s2),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "haiku".to_owned(),
                external_session_id: "sess-1".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ),
        make_env(
            7,
            1_795_680_006_000,
            &p,
            Some(&job),
            Some(&s2),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 1200,
                    output: 300,
                    total: 1500,
                    ..TokenUsage::default()
                },
            },
        ),
        make_env(
            8,
            1_795_680_007_000,
            &p,
            Some(&job),
            Some(&s3),
            Event::StepSkipped {
                reason: SkipReason::WhenFalse,
            },
        ),
    ];

    let app = live_app(make_project("maestro", None), &events);
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("status [done]"));
    assert!(text.contains("summarize [running] claude 1.5k"));
    assert!(text.contains("optional [queued] [skip]"));
    insta::assert_snapshot!("snapshot_live_workflow_step_states", text);
}

#[test]
fn snapshot_agents_quota_meter_5h_7d() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-quota").unwrap();
    let step = StepId::new("spec").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "spec-flow".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            Some(&step),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "opus".to_owned(),
                external_session_id: "sess-q".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&step),
            Event::QuotaObserved {
                agent: AgentKind::Claude,
                quota: QuotaSnapshot {
                    status: "allowed_warning".to_owned(),
                    rate_limit_type: Some("five_hour".to_owned()),
                    resets_at: None,
                    five_hour: Some(0.82),
                    seven_day: Some(0.41),
                },
            },
        ),
    ];

    let app = live_app(make_project("maestro", None), &events);
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("cupo 5h:82% 7d:41%"));
    assert!(text.contains("estado: allowed_warning"));
    insta::assert_snapshot!("snapshot_agents_quota_meter_5h_7d", text);
}

#[test]
fn snapshot_tokens_step_job_today_and_budget() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-tok").unwrap();
    let step = StepId::new("summarize").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            Some(&step),
            Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 10_000,
                    output: 2_000,
                    cache_read: 6_000,
                    total: 18_000,
                    ..TokenUsage::default()
                },
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&step),
            Event::QuotaObserved {
                agent: AgentKind::Claude,
                quota: QuotaSnapshot {
                    status: "allowed".to_owned(),
                    rate_limit_type: Some("five_hour".to_owned()),
                    resets_at: None,
                    five_hour: Some(0.25),
                    seven_day: Some(0.10),
                },
            },
        ),
    ];

    let app = live_app(make_project("maestro", Some(100_000)), &events);
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("paso  18.0k"));
    assert!(text.contains("job   18.0k"));
    assert!(text.contains("hoy   18.0k/100.0k"));
    assert!(text.contains("cache 6.0k"));
    insta::assert_snapshot!("snapshot_tokens_step_job_today_and_budget", text);
}

#[test]
fn snapshot_approval_detail_with_artifact_preview() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-prev").unwrap();
    let s1 = StepId::new("summarize").unwrap();
    let s2 = StepId::new("approve-impl").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            Some(&s1),
            Event::ArtifactWritten {
                rel_path: "summary.md".to_owned(),
                sha256: sha256_hex("summary"),
                bytes: 42,
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&s2),
            Event::ApprovalRequested {
                id: "j-prev.approve-impl.1".to_owned(),
                summary: "revisar summary.md".to_owned(),
            },
        ),
    ];

    let mut app = live_app(make_project("maestro", None), &events);
    app.set_artifact_preview(Arc::new(FakePreview {
        lines: vec![
            "# Resumen".to_owned(),
            "Repo limpio en main".to_owned(),
            "Listo para implementar".to_owned(),
        ],
    }));
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("j-prev.approve-impl.1: revisar summary.md"));
    assert!(text.contains("| # Resumen"));
    assert!(text.contains("| Repo limpio en main"));
    insta::assert_snapshot!("snapshot_approval_detail_with_artifact_preview", text);
}

#[test]
fn snapshot_permission_approval_lists_denied_tools() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-perm").unwrap();
    let step = StepId::new("implement").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "hello-e2e".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            Some(&step),
            Event::PermissionDenied {
                agent: AgentKind::Claude,
                tools: vec!["Write".to_owned(), "Bash(cargo test:*)".to_owned()],
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&step),
            Event::ApprovalRequested {
                id: "j-perm.implement.1".to_owned(),
                summary: "permiso requerido".to_owned(),
            },
        ),
    ];

    let app = live_app(make_project("maestro", None), &events);
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("tools denegados: Write, Bash(cargo test:*)"));
    insta::assert_snapshot!("snapshot_permission_approval_lists_denied_tools", text);
}

#[test]
fn snapshot_fallback_badge_on_agent_row() {
    let p = ProjectId::new("maestro").unwrap();
    let job = JobId::new("j-fb").unwrap();
    let step = StepId::new("spec").unwrap();

    let events = vec![
        make_env(
            1,
            1_795_680_000_000,
            &p,
            Some(&job),
            None,
            Event::JobCreated {
                workflow: "spec-flow".to_owned(),
                ticket: None,
                repos: Vec::new(),
                cwd_repo: None,
            },
        ),
        make_env(
            2,
            1_795_680_001_000,
            &p,
            Some(&job),
            Some(&step),
            Event::AgentInit {
                agent: AgentKind::Claude,
                model: "opus".to_owned(),
                external_session_id: "sess-1".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        ),
        make_env(
            3,
            1_795_680_002_000,
            &p,
            Some(&job),
            Some(&step),
            Event::StepFinished {
                outcome: Outcome::Failure(ErrorCode::QuotaExhausted),
                exit_code: Some(1),
            },
        ),
        make_env(
            4,
            1_795_680_003_000,
            &p,
            Some(&job),
            Some(&step),
            Event::FallbackTriggered {
                from: AgentKind::Claude,
                from_model: "opus".to_owned(),
                to: AgentKind::Agy,
                to_model: "neon".to_owned(),
                code: ErrorCode::QuotaExhausted,
            },
        ),
    ];

    let app = live_app(make_project("maestro", None), &events);
    let text = buffer_text(&render_app(&app));
    assert!(text.contains("agy · neon [fb←claude]"));
    insta::assert_snapshot!("snapshot_fallback_badge_on_agent_row", text);
}
