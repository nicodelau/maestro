#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/config_loader.rs"]
mod config_loader;

#[allow(dead_code)]
#[path = "../src/project_cmd.rs"]
mod project_cmd;

#[allow(dead_code)]
#[path = "../src/tui_runner.rs"]
mod tui_runner;

use std::fs;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    approval_id, now_ms, AgentKind, Control, ControlOrigin, ControlQueue, Event, EventEnvelope,
    EventSink, JobId, JobStatus, Profile, ProjectId, QuotaSnapshot, StepId, TokenUsage,
};
use maestro_store::Store;
use maestro_tui::{Keymap, ModalState, ProjectView, TabBadge};
use tempfile::tempdir;

use crate::config_loader::load_profile;
use crate::paths::ConfigPaths;
use crate::project_cmd::{create_project, RepoInput};
use crate::tui_runner::{
    build_app, dispatch_ui_commands_with, refresh_views_from_store, BackgroundRunSpec,
    BackgroundSpawner, DispatchContext, ExitSlot, LaunchTracker,
};

struct NoopSpawner;

impl BackgroundSpawner for NoopSpawner {
    fn spawn(&self, _spec: &BackgroundRunSpec) -> maestro_core::Result<ExitSlot> {
        panic!("live_tui tests must not spawn background processes");
    }
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root should canonicalize")
}

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
    .with_maestro_home(repo_root())
}

#[test]
fn tui_tail_applies_new_events_incrementally() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    fs::create_dir_all(home.join("Projects/alpha/.git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        project.clone(),
        None,
        vec![RepoInput {
            name: None,
            path: "~/Projects/alpha".to_owned(),
            primary: true,
            check: None,
        }],
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let job = JobId::new("j20261126-110000-aa01").unwrap();
    let step = StepId::new("summarize").unwrap();
    let base_ts = now_ms();

    store
        .create_job_with_runner(&project, &job, "hello-e2e", 1234)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::AgentInit {
                agent: AgentKind::Claude,
                model: "haiku".to_owned(),
                external_session_id: "sess-1".to_owned(),
                permission_mode: Some("default".to_owned()),
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::TokenUsage {
                agent: AgentKind::Claude,
                usage: TokenUsage {
                    input: 400,
                    output: 600,
                    cache_read: 0,
                    cache_creation: 0,
                    thinking: 0,
                    total: 1000,
                },
            },
        })
        .unwrap();

    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    assert!(app.live);
    assert_eq!(app.tabs.len(), 1);
    let seq_initial = app.tabs[0].view.last_seq;
    assert!(seq_initial > 0);
    assert_eq!(app.tabs[0].view.badge, TabBadge::Running);
    assert_eq!(app.tabs[0].view.tokens.job_tokens, 1000);
    assert_eq!(
        app.tabs[0].view.step_row(&step).map(|r| r.status),
        Some(JobStatus::Running)
    );

    // Inject a client-local line; incremental tail must preserve it (no re-fold from seq 0).
    app.tabs[0]
        .view
        .push_log_line("LOCAL_SENTINEL_NO_REFOLD".to_owned());

    let apr_id = approval_id(&job, &step, 1);
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts + 100,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::QuotaObserved {
                agent: AgentKind::Claude,
                quota: QuotaSnapshot {
                    status: "allowed".to_owned(),
                    rate_limit_type: Some("five_hour".to_owned()),
                    resets_at: Some(1_795_710_600),
                    five_hour: Some(0.12),
                    seven_day: Some(0.45),
                },
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts + 110,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts + 120,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: base_ts + 130,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalRequested {
                id: apr_id.clone(),
                summary: "confirmar paso".to_owned(),
            },
        })
        .unwrap();

    refresh_views_from_store(&mut app, &store);
    let seq_after_wait = app.tabs[0].view.last_seq;
    assert!(seq_after_wait > seq_initial);
    assert!(app.tabs[0]
        .view
        .log
        .iter()
        .any(|line| line == "LOCAL_SENTINEL_NO_REFOLD"));
    assert_eq!(app.tabs[0].view.approvals.len(), 1);
    assert_eq!(app.tabs[0].view.approvals[0].id, apr_id);
    assert_eq!(app.tabs[0].view.badge, TabBadge::Approvals(1));
    let quota = app.tabs[0]
        .view
        .quota_meter
        .as_ref()
        .expect("quota meter populated");
    assert_eq!(quota.five_hour, Some(0.12));
    assert_eq!(quota.seven_day, Some(0.45));

    // Resolve approval and complete step + job.
    for ev in [
        EventEnvelope {
            seq: None,
            ts_ms: base_ts + 200,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::ApprovalResolved {
                id: apr_id,
                approved: true,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: base_ts + 210,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::WaitingApproval,
                to: JobStatus::Running,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: base_ts + 220,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::WaitingApproval,
                to: JobStatus::Running,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: base_ts + 230,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: Some(step.clone()),
            event: Event::StepStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        },
        EventEnvelope {
            seq: None,
            ts_ms: base_ts + 240,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::Done,
            },
        },
    ] {
        store.append(ev).unwrap();
    }

    refresh_views_from_store(&mut app, &store);
    let seq_done = app.tabs[0].view.last_seq;
    assert!(seq_done > seq_after_wait);
    assert!(app.tabs[0].view.approvals.is_empty());
    assert_eq!(app.tabs[0].view.badge, TabBadge::Done);
    assert_eq!(
        app.tabs[0].view.step_row(&step).map(|r| r.status),
        Some(JobStatus::Done)
    );

    // Calling refresh again without new events is a no-op.
    refresh_views_from_store(&mut app, &store);
    assert_eq!(app.tabs[0].view.last_seq, seq_done);

    // Incremental projection matches full fold across all projected state.
    let all_events = store.events_for_project(&project, 0, 500).unwrap();
    let folded = ProjectView::fold(&project, &all_events);
    let view = &app.tabs[0].view;
    assert_eq!(view.steps, folded.steps);
    assert_eq!(view.agents, folded.agents);
    assert_eq!(view.tokens, folded.tokens);
    assert_eq!(view.quota_meter, folded.quota_meter);
    assert_eq!(view.approvals, folded.approvals);
    assert_eq!(view.workflow, folded.workflow);
    assert_eq!(view.badge, folded.badge);
    assert_eq!(view.last_seq, folded.last_seq);
}

#[test]
fn tui_commands_become_controls() {
    let dir = tempdir().unwrap();
    let home = dir.path().join("home");
    let paths = isolated_paths(dir.path(), Profile::Personal);
    fs::create_dir_all(home.join("Projects/alpha/.git")).unwrap();

    let mut loaded = load_profile(Profile::Personal, &paths).unwrap();
    loaded.guard = loaded.guard.with_home(&home);
    let project = ProjectId::new("alpha").unwrap();
    create_project(
        &loaded,
        &paths,
        project.clone(),
        None,
        vec![RepoInput {
            name: None,
            path: "~/Projects/alpha".to_owned(),
            primary: true,
            check: None,
        }],
    )
    .unwrap();

    let store = Store::open(&paths.sqlite_db(), Profile::Personal).unwrap();
    let job = JobId::new("j20261126-120000-cc01").unwrap();
    let step = StepId::new("gate").unwrap();
    let ts = now_ms();

    store
        .create_job_with_runner(&project, &job, "hello-e2e", 999)
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Queued,
                to: JobStatus::Running,
            },
        })
        .unwrap();
    store
        .append(EventEnvelope {
            seq: None,
            ts_ms: ts,
            profile: Profile::Personal,
            project: project.clone(),
            job: Some(job.clone()),
            step: None,
            event: Event::JobStatusChanged {
                from: JobStatus::Running,
                to: JobStatus::WaitingApproval,
            },
        })
        .unwrap();

    let apr1 = approval_id(&job, &step, 1);
    let apr2 = approval_id(&job, &step, 2);
    for (id, summary) in [(&apr1, "primera"), (&apr2, "segunda")] {
        store
            .append(EventEnvelope {
                seq: None,
                ts_ms: ts,
                profile: Profile::Personal,
                project: project.clone(),
                job: Some(job.clone()),
                step: Some(step.clone()),
                event: Event::ApprovalRequested {
                    id: id.clone(),
                    summary: summary.to_owned(),
                },
            })
            .unwrap();
    }

    let events_before = store.events_for_project(&project, 0, 500).unwrap().len();
    let mut app = build_app(&loaded, &paths, None, false).unwrap();
    let mut keymap = Keymap::default();
    let spawner = NoopSpawner;
    let tracker = LaunchTracker::new();
    let ctx = DispatchContext {
        store: &store,
        loaded: &loaded,
        paths: &paths,
        spawner: &spawner,
        tracker: &tracker,
    };

    // 1. `a` then `y` emits Approve for focused approval -> enqueued with origin=tui.
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
    );
    assert!(matches!(app.modal, Some(ModalState::ConfirmApprove { .. })));
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    );
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());

    // 2. `Down` -> `r` -> `y` emits Reject for second approval -> enqueued with origin=tui.
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
    );
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE),
    );
    assert!(matches!(app.modal, Some(ModalState::ConfirmReject { .. })));
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    );
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());

    // 3. `c` -> `y` emits CancelJob for active live job -> enqueued with origin=tui.
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
    );
    assert!(matches!(
        app.modal,
        Some(ModalState::ConfirmCancelJob { .. })
    ));
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE),
    );
    assert!(dispatch_ui_commands_with(&mut app, &ctx).is_empty());

    let controls = store.pending(&job).unwrap();
    assert_eq!(controls.len(), 3);
    assert_eq!(controls[0].control, Control::Approve { approval_id: apr1 });
    assert_eq!(controls[0].origin, ControlOrigin::Tui);
    assert_eq!(controls[1].control, Control::Reject { approval_id: apr2 });
    assert_eq!(controls[1].origin, ControlOrigin::Tui);
    assert_eq!(controls[2].control, Control::Cancel);
    assert_eq!(controls[2].origin, ControlOrigin::Tui);

    // TUI never writes events directly into the job's event log (§7.7).
    let events_after = store.events_for_project(&project, 0, 500).unwrap().len();
    assert_eq!(events_after, events_before);

    // Preserve `q` (ConfirmQuit) and `Ctrl-a q` (immediate Quit) behaviors.
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
    );
    assert!(matches!(app.modal, Some(ModalState::ConfirmQuit)));
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE),
    );
    assert!(app.modal.is_none());
    assert!(!app.should_quit);

    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL),
    );
    app.handle_key(
        &mut keymap,
        KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE),
    );
    assert!(app.should_quit);
}
