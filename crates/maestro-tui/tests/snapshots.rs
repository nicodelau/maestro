use maestro_core::{
    Event, EventEnvelope, JobId, JobStatus, Outcome, Profile, ProjectConfig, ProjectId, StepId,
};
use maestro_tui::{demo, Action, App, ProjectView, ResolvedTheme, Session};
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::Color;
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

fn make_project(id: &str, profile: Profile) -> ProjectConfig {
    ProjectConfig {
        id: ProjectId::new(id).unwrap(),
        name: id.to_owned(),
        profile,
        repo: format!("~/Projects/{id}"),
        default_branch: "main".to_owned(),
        workflows: vec!["ticket-to-pr".to_owned()],
        router: None,
        mcp: vec![],
        budget: None,
        layout: "default".to_owned(),
        memory: None,
        notify: None,
    }
}

fn demo_app(profile: Profile, names: &[&str]) -> App {
    let ids: Vec<ProjectId> = names
        .iter()
        .map(|n| ProjectId::new(*n).unwrap())
        .collect();
    let events = demo::fake_events(profile, &ids);
    let views = ids
        .iter()
        .map(|id| (make_project(id.as_str(), profile), ProjectView::fold(id, &events)))
        .collect();
    let session = Session::default_for(profile, &ids);
    let theme = ResolvedTheme::for_profile_default(profile).raw;
    App::new(profile, theme, session, views)
}

fn render_app(app: &App) -> Buffer {
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| app.render(f)).unwrap();
    terminal.backend().buffer().clone()
}

#[test]
fn snapshot_personal_shell_three_tabs() {
    let app = demo_app(Profile::Personal, &["maestro", "blog", "api"]);
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    insta::assert_snapshot!("snapshot_personal_shell_three_tabs", buffer_text(&buf));
}

#[test]
fn snapshot_work_frame_uses_amber_accent() {
    let app = demo_app(Profile::Work, &["app-link", "sms-app", "auth"]);
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0xF5, 0xA6, 0x23));
    insta::assert_snapshot!("snapshot_work_frame_uses_amber_accent", buffer_text(&buf));
}

#[test]
fn snapshot_personal_frame_uses_teal_accent() {
    let app = demo_app(Profile::Personal, &["maestro"]);
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    insta::assert_snapshot!("snapshot_personal_frame_uses_teal_accent", buffer_text(&buf));
}

#[test]
fn snapshot_tab_bar_badges() {
    let p_run = ProjectId::new("run-proj").unwrap();
    let p_apr = ProjectId::new("apr-proj").unwrap();
    let p_done = ProjectId::new("done-proj").unwrap();
    let p_idle = ProjectId::new("idle-proj").unwrap();
    let p_fail = ProjectId::new("fail-proj").unwrap();

    let mut events = demo::fake_events(
        Profile::Personal,
        &[
            p_run.clone(),
            p_apr.clone(),
            p_done.clone(),
            p_idle.clone(),
        ],
    );
    events.push(EventEnvelope {
        seq: Some(50),
        ts_ms: 50_000,
        profile: Profile::Personal,
        project: p_fail.clone(),
        job: Some(JobId::new("job-f").unwrap()),
        step: Some(StepId::new("verify").unwrap()),
        event: Event::StepFinished {
            outcome: Outcome::Failure(maestro_core::ErrorCode::Unknown),
            exit_code: Some(1),
        },
    });
    events.push(EventEnvelope {
        seq: Some(51),
        ts_ms: 51_000,
        profile: Profile::Personal,
        project: p_fail.clone(),
        job: Some(JobId::new("job-f").unwrap()),
        step: None,
        event: Event::JobStatusChanged {
            from: JobStatus::Running,
            to: JobStatus::Blocked,
        },
    });

    let ids = vec![p_run, p_apr, p_fail, p_done, p_idle];
    let views = ids
        .iter()
        .map(|id| {
            (
                make_project(id.as_str(), Profile::Personal),
                ProjectView::fold(id, &events),
            )
        })
        .collect();
    let session = Session::default_for(Profile::Personal, &ids);
    let theme = ResolvedTheme::for_profile_default(Profile::Personal).raw;
    let app = App::new(Profile::Personal, theme, session, views);

    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    insta::assert_snapshot!("snapshot_tab_bar_badges", buffer_text(&buf));
}

#[test]
fn snapshot_approvals_bar_shows_background_project() {
    let app = demo_app(Profile::Personal, &["maestro", "blog", "api"]);
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    let text = buffer_text(&buf);
    assert!(text.contains("2:blog espera aprobacion: gh pr create"));
    insta::assert_snapshot!(
        "snapshot_approvals_bar_shows_background_project",
        text
    );
}

#[test]
fn snapshot_tokens_panel_from_usage_events() {
    let app = demo_app(Profile::Personal, &["maestro", "blog", "api"]);
    let buf = render_app(&app);
    assert_eq!(buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));
    let text = buffer_text(&buf);
    assert!(text.contains("paso  18.6k"));
    assert!(text.contains("job   18.6k"));
    assert!(text.contains("cache 4.0k"));
    insta::assert_snapshot!("snapshot_tokens_panel_from_usage_events", text);
}

#[test]
fn snapshot_zoom_picker_and_close_dialog() {
    let mut app = demo_app(Profile::Personal, &["maestro", "blog", "api"]);
    app.apply(Action::ToggleZoom);
    let zoom_buf = render_app(&app);
    assert_eq!(zoom_buf[(0, 0)].fg, Color::Rgb(0x2E, 0xC4, 0xB6));

    app.apply(Action::OpenPicker);
    let picker_buf = render_app(&app);

    app.apply(Action::Close);
    let close_buf = render_app(&app);

    let combined = format!(
        "=== ZOOM ===\n{}\n=== PICKER ===\n{}\n=== CLOSE ===\n{}",
        buffer_text(&zoom_buf),
        buffer_text(&picker_buf),
        buffer_text(&close_buf),
    );
    insta::assert_snapshot!("snapshot_zoom_picker_and_close_dialog", combined);
}
