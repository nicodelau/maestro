use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId, Theme,
};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::Frame;

use crate::commands::UiCommand;
use crate::keymap::{Action, Keymap};
use crate::picker::{PickerItem, ProjectPicker};
use crate::preview::ArtifactPreview;
use crate::projection::{ApprovalRow, ProjectView};
use crate::session::{Session, SESSION_VERSION};
use crate::theme::ResolvedTheme;
use crate::widgets;

/// Duration a newly spawned `ask` launch blocks a duplicate submit before `JobCreated` arrives.
pub const PENDING_LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone)]
pub struct TabEntry {
    pub config: ProjectConfig,
    pub view: ProjectView,
    pub approval_focus: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateProjectField {
    Id,
    Repo,
    Check,
}

impl CreateProjectField {
    pub fn next(self) -> Self {
        match self {
            Self::Id => Self::Repo,
            Self::Repo => Self::Check,
            Self::Check => Self::Id,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Id => Self::Check,
            Self::Repo => Self::Id,
            Self::Check => Self::Repo,
        }
    }
}

/// Splits the optional check command input on whitespace into an argv vector.
pub fn split_check_argv(raw: &str) -> Option<Vec<String>> {
    let argv: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
    if argv.is_empty() {
        None
    } else {
        Some(argv)
    }
}

#[derive(Debug, Clone)]
pub enum ModalState {
    Picker(ProjectPicker),
    CreateProject {
        id: String,
        repo: String,
        check: String,
        focus: CreateProjectField,
        error: Option<String>,
    },
    Rename {
        project: ProjectId,
        input: String,
    },
    ConfirmClose {
        project: ProjectId,
    },
    ConfirmApprove {
        approval_id: String,
        summary: String,
    },
    ConfirmReject {
        approval_id: String,
        summary: String,
    },
    ConfirmCancelJob {
        job_id: JobId,
    },
    ConfirmQuit,
    Help,
}

/// Root TUI application state.
#[derive(Clone)]
pub struct App {
    pub profile: Profile,
    pub theme: ResolvedTheme,
    pub tabs: Vec<TabEntry>,
    pub active: usize,
    pub last: Option<usize>,
    pub zoom: bool,
    pub modal: Option<ModalState>,
    pub should_quit: bool,
    pub live: bool,
    pub request_focused: bool,
    pub request_input: String,
    pub status_notice: Option<String>,
    pending_commands: Vec<UiCommand>,
    pending_launches: BTreeMap<ProjectId, Instant>,
    artifact_preview: Option<Arc<dyn ArtifactPreview>>,
}

impl std::fmt::Debug for App {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("App")
            .field("profile", &self.profile)
            .field("tabs", &self.tabs)
            .field("active", &self.active)
            .field("last", &self.last)
            .field("zoom", &self.zoom)
            .field("modal", &self.modal)
            .field("should_quit", &self.should_quit)
            .field("live", &self.live)
            .field("request_focused", &self.request_focused)
            .field("request_input_len", &self.request_input.len())
            .field("status_notice", &self.status_notice)
            .field("pending_commands", &self.pending_commands)
            .field("pending_launches", &self.pending_launches.len())
            .field("has_artifact_preview", &self.artifact_preview.is_some())
            .finish()
    }
}

impl App {
    pub fn new(
        profile: Profile,
        theme: Theme,
        session: Session,
        views: Vec<(ProjectConfig, ProjectView)>,
    ) -> Self {
        let resolved_theme = ResolvedTheme::from_theme(&theme)
            .unwrap_or_else(|_| ResolvedTheme::for_profile_default(profile));

        let mut remaining: Vec<TabEntry> = views
            .into_iter()
            .map(|(config, view)| TabEntry {
                config,
                view,
                approval_focus: 0,
            })
            .collect();

        let mut ordered = Vec::with_capacity(remaining.len());
        for tab_id in &session.tabs {
            if let Some(pos) = remaining.iter().position(|t| &t.config.id == tab_id) {
                ordered.push(remaining.remove(pos));
            }
        }
        ordered.extend(remaining);

        let active = session
            .active
            .as_ref()
            .and_then(|id| ordered.iter().position(|t| &t.config.id == id))
            .unwrap_or(0);

        let last = session
            .last
            .as_ref()
            .and_then(|id| ordered.iter().position(|t| &t.config.id == id))
            .filter(|&idx| idx != active);

        Self {
            profile,
            theme: resolved_theme,
            tabs: ordered,
            active,
            last,
            zoom: session.zoom,
            modal: None,
            should_quit: false,
            live: false,
            request_focused: false,
            request_input: String::new(),
            status_notice: None,
            pending_commands: Vec::new(),
            pending_launches: BTreeMap::new(),
            artifact_preview: None,
        }
    }

    pub fn active_tab(&self) -> Option<&TabEntry> {
        self.tabs.get(self.active)
    }

    pub fn set_live(&mut self, live: bool) {
        self.live = live;
    }

    pub fn set_artifact_preview(&mut self, p: Arc<dyn ArtifactPreview>) {
        self.live = true;
        self.artifact_preview = Some(p);
    }

    pub fn set_status_notice(&mut self, msg: impl Into<String>) {
        self.status_notice = Some(msg.into());
    }

    pub fn clear_status_notice(&mut self) {
        self.status_notice = None;
    }

    pub fn mark_launch_pending(&mut self, project: ProjectId) {
        self.mark_launch_pending_at(project, Instant::now());
    }

    pub fn mark_launch_pending_at(&mut self, project: ProjectId, at: Instant) {
        self.pending_launches.insert(project, at);
    }

    pub fn clear_pending_launch(&mut self, project: &ProjectId) {
        self.pending_launches.remove(project);
    }

    pub fn has_pending_launch(&self, project: &ProjectId) -> bool {
        self.has_pending_launch_at(project, Instant::now())
    }

    pub fn has_pending_launch_at(&self, project: &ProjectId, now: Instant) -> bool {
        self.pending_launches
            .get(project)
            .is_some_and(|started| now.saturating_duration_since(*started) < PENDING_LAUNCH_TIMEOUT)
    }

    pub fn prune_expired_launches(&mut self, now: Instant) {
        self.pending_launches
            .retain(|_, started| now.saturating_duration_since(*started) < PENDING_LAUNCH_TIMEOUT);
    }

    pub fn set_create_project_error(&mut self, msg: impl Into<String>) {
        if let Some(ModalState::CreateProject { error, .. }) = &mut self.modal {
            *error = Some(msg.into());
        }
    }

    /// Synchronizes the open project list with `projects` (preserving existing views) and focuses
    /// `focus_id`.
    pub fn refresh_projects_and_focus(
        &mut self,
        projects: Vec<ProjectConfig>,
        focus_id: &ProjectId,
    ) {
        for cfg in projects {
            if let Some(existing) = self.tabs.iter_mut().find(|t| t.config.id == cfg.id) {
                existing.config = cfg;
            } else {
                let id = cfg.id.clone();
                self.tabs.push(TabEntry {
                    config: cfg,
                    view: ProjectView::for_project(id),
                    approval_focus: 0,
                });
            }
        }

        if let Some(pos) = self.tabs.iter().position(|t| &t.config.id == focus_id) {
            if self.tabs.len() > 1 && pos != self.active && self.active < self.tabs.len() {
                self.last = Some(self.active);
            }
            self.active = pos;
        }
    }

    pub fn apply_events(&mut self, project: &ProjectId, events: &[EventEnvelope]) {
        self.live = true;
        if events
            .iter()
            .any(|e| &e.project == project && matches!(e.event, Event::JobCreated { .. }))
        {
            self.pending_launches.remove(project);
        }
        for tab in &mut self.tabs {
            if &tab.config.id == project {
                tab.view.apply_events(project, events);
                if tab.view.approvals.is_empty() {
                    tab.approval_focus = 0;
                } else if tab.approval_focus >= tab.view.approvals.len() {
                    tab.approval_focus = tab.view.approvals.len() - 1;
                }
            }
        }
    }

    pub fn take_commands(&mut self) -> Vec<UiCommand> {
        std::mem::take(&mut self.pending_commands)
    }

    pub fn focused_approval(&self) -> Option<&ApprovalRow> {
        let tab = self.active_tab()?;
        if tab.view.approvals.is_empty() {
            return None;
        }
        let idx = tab.approval_focus.min(tab.view.approvals.len() - 1);
        tab.view.approvals.get(idx)
    }

    pub fn handle_key(&mut self, keymap: &mut Keymap, key: KeyEvent) -> Action {
        if self.modal.is_some() {
            self.handle_modal_key(key);
            return Action::None;
        }
        if self.request_focused {
            self.handle_request_key(key);
            return Action::None;
        }
        let action = keymap.handle(key);
        let ret = action.clone();
        self.apply(action);
        ret
    }

    pub fn handle_request_key(&mut self, key: KeyEvent) {
        if !self.request_focused {
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.request_focused = false;
                self.request_input.clear();
            }
            KeyCode::Backspace => {
                self.request_input.pop();
            }
            KeyCode::Enter => {
                let text = self.request_input.trim().to_owned();
                self.request_focused = false;
                self.request_input.clear();
                if !text.is_empty() {
                    let now = Instant::now();
                    self.prune_expired_launches(now);
                    let active = self
                        .active_tab()
                        .map(|t| (t.config.id.clone(), t.view.has_live_ask()));
                    if let Some((project, has_live)) = active {
                        if has_live || self.has_pending_launch_at(&project, now) {
                            self.status_notice =
                                Some(format!("ya hay un pedido corriendo en {project}"));
                        } else {
                            self.mark_launch_pending_at(project.clone(), now);
                            self.pending_commands
                                .push(UiCommand::SubmitRequest { project, text });
                        }
                    }
                }
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.request_input.push(c);
            }
            _ => {}
        }
    }

    pub fn apply(&mut self, a: Action) {
        match a {
            Action::GoTo(idx) => {
                if idx < self.tabs.len() && idx != self.active {
                    self.last = Some(self.active);
                    self.active = idx;
                }
            }
            Action::Next => {
                if self.tabs.len() > 1 {
                    self.last = Some(self.active);
                    self.active = (self.active + 1) % self.tabs.len();
                }
            }
            Action::Prev => {
                if self.tabs.len() > 1 {
                    self.last = Some(self.active);
                    self.active = (self.active + self.tabs.len() - 1) % self.tabs.len();
                }
            }
            Action::Last => {
                if let Some(prev) = self.last {
                    if prev < self.tabs.len() && prev != self.active {
                        let cur = self.active;
                        self.active = prev;
                        self.last = Some(cur);
                    }
                }
            }
            Action::OpenPicker => {
                let items = self
                    .tabs
                    .iter()
                    .map(|tab| PickerItem {
                        id: tab.config.id.clone(),
                        name: tab.config.name.clone(),
                        repo: tab.config.repo.clone(),
                        badge: tab.view.badge,
                        tokens: tab.view.tokens.job_tokens,
                    })
                    .collect();
                self.modal = Some(ModalState::Picker(ProjectPicker::new(items)));
            }
            Action::CreateProject => {
                self.modal = Some(ModalState::CreateProject {
                    id: String::new(),
                    repo: String::new(),
                    check: String::new(),
                    focus: CreateProjectField::Id,
                    error: None,
                });
            }
            Action::Rename => {
                if let Some(tab) = self.tabs.get(self.active) {
                    self.modal = Some(ModalState::Rename {
                        project: tab.config.id.clone(),
                        input: tab.config.name.clone(),
                    });
                }
            }
            Action::Close => {
                if let Some(tab) = self.tabs.get(self.active) {
                    if tab.view.has_live_jobs() {
                        self.modal = Some(ModalState::ConfirmClose {
                            project: tab.config.id.clone(),
                        });
                    } else {
                        self.close_active_tab();
                    }
                }
            }
            Action::ToggleZoom => {
                self.zoom = !self.zoom;
            }
            Action::ConfirmQuit => {
                self.modal = Some(ModalState::ConfirmQuit);
            }
            Action::Quit => {
                self.should_quit = true;
            }
            Action::Passthrough(key) => {
                if self.modal.is_none() && !self.request_focused {
                    self.handle_passthrough_key(key);
                }
            }
            Action::SendLiteralCtrlA | Action::None => {}
        }
    }

    fn handle_passthrough_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('?')
            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        {
            self.modal = Some(ModalState::Help);
            return;
        }
        if key.code == KeyCode::Char('R')
            && matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT)
        {
            self.trigger_retry_blocked_job();
            return;
        }
        if key.modifiers != KeyModifiers::NONE {
            return;
        }
        match key.code {
            KeyCode::Char('i') => {
                if self.active_tab().is_some() {
                    self.request_focused = true;
                    self.status_notice = None;
                }
            }
            KeyCode::Enter => {
                if self.active_tab().is_some() && self.focused_approval().is_none() {
                    self.request_focused = true;
                    self.status_notice = None;
                }
            }
            KeyCode::Up => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    let len = tab.view.approvals.len();
                    if len > 0 {
                        let cur = tab.approval_focus.min(len - 1);
                        tab.approval_focus = if cur == 0 { len - 1 } else { cur - 1 };
                    }
                }
            }
            KeyCode::Down => {
                if let Some(tab) = self.tabs.get_mut(self.active) {
                    let len = tab.view.approvals.len();
                    if len > 0 {
                        let cur = tab.approval_focus.min(len - 1);
                        tab.approval_focus = (cur + 1) % len;
                    }
                }
            }
            KeyCode::Char('a') => {
                if let Some(apr) = self.focused_approval().cloned() {
                    self.modal = Some(ModalState::ConfirmApprove {
                        approval_id: apr.id,
                        summary: apr.summary,
                    });
                }
            }
            KeyCode::Char('r') => {
                if let Some(apr) = self.focused_approval().cloned() {
                    self.modal = Some(ModalState::ConfirmReject {
                        approval_id: apr.id,
                        summary: apr.summary,
                    });
                }
            }
            KeyCode::Char('c') => {
                if let Some(tab) = self.active_tab() {
                    if let Some(wf) = &tab.view.workflow {
                        let is_live_job = matches!(
                            wf.status,
                            JobStatus::Queued
                                | JobStatus::Running
                                | JobStatus::WaitingApproval
                                | JobStatus::Verifying
                        );
                        if is_live_job {
                            if let Some(job_id) = &wf.job_id {
                                self.modal = Some(ModalState::ConfirmCancelJob {
                                    job_id: job_id.clone(),
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn trigger_retry_blocked_job(&mut self) {
        let now = Instant::now();
        self.prune_expired_launches(now);
        let target = self.active_tab().and_then(|tab| {
            let wf = tab.view.workflow.as_ref()?;
            if wf.status != JobStatus::Blocked {
                return None;
            }
            let job = wf.job_id.clone()?;
            Some((
                tab.config.id.clone(),
                wf.name == "ask",
                tab.view.has_live_ask(),
                job,
            ))
        });
        let Some((project, is_ask, has_live_ask, job)) = target else {
            return;
        };
        if (is_ask && has_live_ask) || self.has_pending_launch_at(&project, now) {
            self.status_notice = Some(format!("ya hay un pedido corriendo en {project}"));
            return;
        }
        self.mark_launch_pending_at(project, now);
        self.pending_commands.push(UiCommand::RetryJob { job });
    }

    pub fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(mut modal) = self.modal.take() else {
            return;
        };

        match (&mut modal, key.code) {
            (ModalState::ConfirmQuit, KeyCode::Char('s' | 'S' | 'y' | 'Y'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                self.should_quit = true;
            }
            (ModalState::ConfirmQuit, _) | (_, KeyCode::Esc) => {}
            (ModalState::Help, KeyCode::Char('?'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {}
            (ModalState::CreateProject { focus, .. }, KeyCode::Tab | KeyCode::Down) => {
                *focus = focus.next();
                self.modal = Some(modal);
            }
            (ModalState::CreateProject { focus, .. }, KeyCode::BackTab | KeyCode::Up) => {
                *focus = focus.prev();
                self.modal = Some(modal);
            }
            (
                ModalState::CreateProject {
                    id,
                    repo,
                    check,
                    focus,
                    error,
                },
                KeyCode::Backspace,
            ) => {
                match focus {
                    CreateProjectField::Id => {
                        id.pop();
                    }
                    CreateProjectField::Repo => {
                        repo.pop();
                    }
                    CreateProjectField::Check => {
                        check.pop();
                    }
                }
                *error = None;
                self.modal = Some(modal);
            }
            (
                ModalState::CreateProject {
                    id,
                    repo,
                    check,
                    focus,
                    error,
                },
                KeyCode::Char(c),
            ) if !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                match focus {
                    CreateProjectField::Id => id.push(c),
                    CreateProjectField::Repo => repo.push(c),
                    CreateProjectField::Check => check.push(c),
                }
                *error = None;
                self.modal = Some(modal);
            }
            (
                ModalState::CreateProject {
                    id,
                    repo,
                    check,
                    error,
                    ..
                },
                KeyCode::Enter,
            ) => {
                let id_trimmed = id.trim().to_owned();
                let repo_trimmed = repo.trim().to_owned();
                let check_argv = split_check_argv(check);
                if id_trimmed.is_empty() {
                    *error = Some("el id del proyecto no puede estar vacío".to_owned());
                } else if ProjectId::new(&id_trimmed).is_err() {
                    *error = Some(format!(
                        "id inválido '{id_trimmed}': usar minúsculas, números y '-' (ej: mi-app)"
                    ));
                } else if repo_trimmed.is_empty() {
                    *error = Some("la ruta del repo no puede estar vacía".to_owned());
                } else {
                    *error = None;
                    self.pending_commands.push(UiCommand::CreateProject {
                        id: id_trimmed,
                        repo: repo_trimmed,
                        check: check_argv,
                    });
                }
                self.modal = Some(modal);
            }
            (ModalState::Picker(picker), KeyCode::Up) => {
                picker.move_up();
                self.modal = Some(modal);
            }
            (ModalState::Picker(picker), KeyCode::Down) => {
                picker.move_down();
                self.modal = Some(modal);
            }
            (ModalState::Picker(picker), KeyCode::Backspace) => {
                picker.pop_char();
                self.modal = Some(modal);
            }
            (ModalState::Picker(picker), KeyCode::Enter) => {
                if let Some(target_id) = picker.selected_item().map(|item| item.id.clone()) {
                    if let Some(idx) = self.tabs.iter().position(|t| t.config.id == target_id) {
                        self.apply(Action::GoTo(idx));
                    }
                }
            }
            (ModalState::Picker(picker), KeyCode::Char(c))
                if !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                picker.push_char(c);
                self.modal = Some(modal);
            }
            (ModalState::ConfirmClose { .. }, KeyCode::Char('a')) => {
                self.close_active_tab();
            }
            (ModalState::ConfirmApprove { approval_id, .. }, KeyCode::Char('y' | 'Y'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                self.pending_commands.push(UiCommand::Approve {
                    approval_id: approval_id.clone(),
                });
            }
            (ModalState::ConfirmApprove { .. }, KeyCode::Char('n' | 'N'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {}
            (ModalState::ConfirmReject { approval_id, .. }, KeyCode::Char('y' | 'Y'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                self.pending_commands.push(UiCommand::Reject {
                    approval_id: approval_id.clone(),
                });
            }
            (ModalState::ConfirmReject { .. }, KeyCode::Char('n' | 'N'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {}
            (ModalState::ConfirmCancelJob { job_id }, KeyCode::Char('y' | 'Y'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                self.pending_commands.push(UiCommand::CancelJob {
                    job: job_id.clone(),
                });
            }
            (ModalState::ConfirmCancelJob { .. }, KeyCode::Char('n' | 'N'))
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) => {}
            (ModalState::Rename { input, .. }, KeyCode::Backspace) => {
                input.pop();
                self.modal = Some(modal);
            }
            (ModalState::Rename { input, .. }, KeyCode::Enter) => {
                let trimmed = input.trim().to_owned();
                if !trimmed.is_empty() {
                    if let Some(tab) = self.tabs.get_mut(self.active) {
                        tab.config.name = trimmed;
                    }
                }
            }
            (ModalState::Rename { input, .. }, KeyCode::Char(c))
                if !key.modifiers.contains(KeyModifiers::CONTROL) =>
            {
                input.push(c);
                self.modal = Some(modal);
            }
            _ => {
                self.modal = Some(modal);
            }
        }
    }

    pub fn close_active_tab(&mut self) {
        if self.tabs.is_empty() || self.active >= self.tabs.len() {
            return;
        }
        let removed = self.active;
        self.tabs.remove(removed);
        if self.tabs.is_empty() {
            self.active = 0;
            self.last = None;
            self.request_focused = false;
            self.request_input.clear();
        } else {
            if self.active >= self.tabs.len() {
                self.active = self.tabs.len() - 1;
            }
            self.last = self
                .last
                .and_then(|l| {
                    if l == removed {
                        None
                    } else if l > removed {
                        Some(l - 1)
                    } else {
                        Some(l)
                    }
                })
                .filter(|&l| l != self.active);
        }
        self.modal = None;
    }

    pub fn dismiss_modal(&mut self) {
        self.modal = None;
    }

    pub fn session(&self) -> Session {
        Session {
            version: SESSION_VERSION,
            profile: self.profile,
            tabs: self.tabs.iter().map(|t| t.config.id.clone()).collect(),
            active: self.tabs.get(self.active).map(|t| t.config.id.clone()),
            last: self
                .last
                .and_then(|idx| self.tabs.get(idx))
                .map(|t| t.config.id.clone()),
            zoom: self.zoom,
        }
    }

    pub fn render(&self, f: &mut Frame) {
        let area = f.area();
        let inner = widgets::frame::render_outer_frame(f, area, self.profile, &self.theme);

        let active_tab = self.active_tab();
        let has_active_approvals =
            self.live && active_tab.is_some_and(|t| !t.view.approvals.is_empty());
        let approvals_height = if has_active_approvals {
            let extra = self.focused_approval().map_or(0, |apr| {
                let avail_w = usize::from(inner.width.max(20));
                let approx_len = 36 + apr.id.len() + apr.summary.chars().count();
                let summary_lines = approx_len.div_ceil(avail_w).max(1);
                u16::try_from(summary_lines.saturating_sub(1)).unwrap_or(3)
            });
            let base = if inner.height >= 18 { 6 } else { 4 };
            let cap = inner.height.saturating_sub(14).max(base);
            base.saturating_add(extra).min(cap)
        } else {
            2
        };

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(8),
                Constraint::Length(approvals_height),
                Constraint::Length(1),
            ])
            .split(inner);

        widgets::tabs::render_tabs(f, rows[0], &self.tabs, self.active, &self.theme);

        if self.zoom {
            if self.request_focused {
                let zoomed_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(4), Constraint::Length(3)])
                    .split(rows[1]);
                widgets::log::render_log(f, zoomed_rows[0], active_tab, true, &self.theme);
                widgets::request::render_request(
                    f,
                    zoomed_rows[1],
                    active_tab,
                    self.request_focused,
                    &self.request_input,
                    self.status_notice.as_deref(),
                    &self.theme,
                );
            } else {
                widgets::log::render_log(f, rows[1], active_tab, true, &self.theme);
            }
        } else {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(30), Constraint::Min(20)])
                .split(rows[1]);

            let left = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(13), Constraint::Min(4)])
                .split(cols[0]);

            let wf_height = if self.live && active_tab.is_some_and(|t| !t.view.steps.is_empty()) {
                if cols[1].height >= 16 {
                    8
                } else {
                    6
                }
            } else {
                6
            };

            let pedido_height = if cols[1].height >= 12 { 3 } else { 1 };
            let right = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(wf_height),
                    Constraint::Min(4),
                    Constraint::Length(pedido_height),
                ])
                .split(cols[1]);

            if self.live {
                widgets::agents::render_agents_live(f, left[0], active_tab, &self.theme);
                widgets::tokens::render_tokens_live(f, left[1], active_tab, &self.theme);
                widgets::workflow::render_workflow_live(f, right[0], active_tab, &self.theme);
                widgets::log::render_log_and_artifact(
                    f,
                    right[1],
                    active_tab,
                    false,
                    self.artifact_preview.as_deref(),
                    &self.theme,
                );
            } else {
                widgets::agents::render_agents(f, left[0], active_tab, &self.theme);
                widgets::tokens::render_tokens(f, left[1], active_tab, &self.theme);
                widgets::workflow::render_workflow(f, right[0], active_tab, &self.theme);
                widgets::log::render_log(f, right[1], active_tab, false, &self.theme);
            }
            widgets::request::render_request(
                f,
                right[2],
                active_tab,
                self.request_focused,
                &self.request_input,
                self.status_notice.as_deref(),
                &self.theme,
            );
        }

        if self.live {
            widgets::approvals::render_approvals_live(
                f,
                rows[2],
                &self.tabs,
                self.active,
                self.artifact_preview.as_deref(),
                &self.theme,
            );
        } else {
            widgets::approvals::render_approvals(f, rows[2], &self.tabs, self.active, &self.theme);
        }
        widgets::frame::render_footer(f, rows[3], self.zoom, &self.theme);

        if let Some(modal) = &self.modal {
            widgets::dialogs::render_modal(f, area, modal, &self.theme);
        }
    }
}
