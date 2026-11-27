use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{
    Event, EventEnvelope, JobId, JobStatus, Profile, ProjectConfig, ProjectId, Theme,
};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::Frame;

use crate::commands::{RepoDraft, UiCommand};
use crate::jira::{
    is_valid_ticket_key, sanitize_inline, JiraIssue, JiraIssueSummary, JiraPanelState, JiraView,
    JIRA_CACHE_TTL,
};
use crate::keymap::{Action, Keymap};
use crate::pathcomplete::{suggest_repo_name, DirLister, ThreadedDirLister};
use crate::picker::{PickerItem, ProjectPicker};
use crate::preview::ArtifactPreview;
use crate::project_modal::{
    is_valid_repo_name, ProjectModalMode, ProjectModalState, MAX_REPOS_PER_PROJECT,
};
use crate::projection::{ApprovalRow, ProjectView};
use crate::session::{Session, SESSION_VERSION};
use crate::theme::ResolvedTheme;
use crate::widgets;
use crate::widgets::request::RequestViewState;

/// Duration a newly spawned `ask` launch is tracked before `JobCreated` arrives.
pub const PENDING_LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// State of the `Ctrl-r` repo multi-selector popup inside PEDIDO (§11.3, criterion 53).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoSelectorState {
    pub items: Vec<(String, bool)>,
    pub cursor: usize,
    pub error: Option<String>,
}

impl RepoSelectorState {
    pub fn new(all_repos: Vec<String>, selected: &[String]) -> Self {
        let mut items: Vec<(String, bool)> = all_repos
            .into_iter()
            .map(|name| {
                let on = selected.is_empty() || selected.contains(&name);
                (name, on)
            })
            .collect();
        if !items.is_empty() && !items.iter().any(|(_, on)| *on) {
            for (_, on) in &mut items {
                *on = true;
            }
        }
        Self {
            items,
            cursor: 0,
            error: None,
        }
    }

    pub fn move_up(&mut self) {
        let len = self.items.len();
        if len > 0 {
            self.cursor = if self.cursor == 0 {
                len - 1
            } else {
                self.cursor - 1
            };
        }
    }

    pub fn move_down(&mut self) {
        let len = self.items.len();
        if len > 0 {
            self.cursor = (self.cursor + 1) % len;
        }
    }

    pub fn toggle_current(&mut self) {
        if let Some((_, on)) = self.items.get_mut(self.cursor) {
            *on = !*on;
            self.error = None;
        }
    }

    pub fn selected_names(&self) -> Vec<String> {
        self.items
            .iter()
            .filter(|(_, on)| *on)
            .map(|(name, _)| name.clone())
            .collect()
    }
}

#[derive(Debug, Clone)]
pub struct TabEntry {
    pub config: ProjectConfig,
    pub repos: Vec<RepoDraft>,
    pub view: ProjectView,
    pub approval_focus: usize,
}

impl TabEntry {
    /// Returns the ordered repository names configured on this tab.
    pub fn repo_names(&self) -> Vec<String> {
        if !self.repos.is_empty() {
            self.repos.iter().map(|r| r.name.clone()).collect()
        } else if let Some(repos) = &self.config.repos {
            repos.iter().map(|r| r.name.clone()).collect()
        } else if let Some(repo) = self.config.repo.as_deref().filter(|s| !s.trim().is_empty()) {
            vec![suggest_repo_name(repo, &[]).unwrap_or_else(|| self.config.id.as_str().to_owned())]
        } else {
            Vec::new()
        }
    }
}

fn default_repos_from_config(cfg: &ProjectConfig) -> Vec<RepoDraft> {
    if cfg.repos.is_some() {
        return cfg
            .repos()
            .into_iter()
            .map(|r| RepoDraft {
                name: r.name,
                path: r.path,
                primary: r.primary,
                check: r.check,
            })
            .collect();
    }
    match cfg.repo.as_deref().map(str::trim) {
        Some(repo) if !repo.is_empty() => {
            let name = suggest_repo_name(repo, &[]).unwrap_or_else(|| cfg.id.as_str().to_owned());
            vec![RepoDraft {
                name,
                path: repo.to_owned(),
                primary: true,
                check: cfg.check.clone(),
            }]
        }
        _ => Vec::new(),
    }
}

fn default_allowlist_repos(profile: Profile) -> Vec<String> {
    match profile {
        Profile::Work => vec!["~/code/*".to_owned()],
        Profile::Personal => vec!["~/Projects/*".to_owned()],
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
        modal: Box<ProjectModalState>,
    },
    EditProjectRepos {
        modal: Box<ProjectModalState>,
    },
    Jira(Box<JiraPanelState>),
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
    pub request_ticket: String,
    pub request_ticket_focused: bool,
    pub request_selected_repos: Vec<String>,
    pub request_repo_selector: Option<RepoSelectorState>,
    pub request_error: Option<String>,
    pub status_notice: Option<String>,
    pending_commands: Vec<UiCommand>,
    pending_launches: BTreeMap<ProjectId, Instant>,
    artifact_preview: Option<Arc<dyn ArtifactPreview>>,
    pending_jira_ticket: Option<String>,
    jira_cache: Option<(Instant, Vec<JiraIssueSummary>)>,
    last_jira_preview: Option<JiraIssue>,
    dir_lister: Arc<dyn DirLister>,
    home_dir: Option<PathBuf>,
    allowlist_repos: Vec<String>,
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
            .field("request_ticket", &self.request_ticket)
            .field("request_ticket_focused", &self.request_ticket_focused)
            .field("request_selected_repos", &self.request_selected_repos)
            .field("request_repo_selector", &self.request_repo_selector)
            .field("request_error", &self.request_error)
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
            .map(|(config, view)| {
                let repos = default_repos_from_config(&config);
                TabEntry {
                    config,
                    repos,
                    view,
                    approval_focus: 0,
                }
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
            request_ticket: String::new(),
            request_ticket_focused: false,
            request_selected_repos: Vec::new(),
            request_repo_selector: None,
            request_error: None,
            status_notice: None,
            pending_commands: Vec::new(),
            pending_launches: BTreeMap::new(),
            artifact_preview: None,
            pending_jira_ticket: None,
            jira_cache: None,
            last_jira_preview: None,
            dir_lister: Arc::new(ThreadedDirLister::default()),
            home_dir: std::env::var_os("HOME").map(PathBuf::from),
            allowlist_repos: default_allowlist_repos(profile),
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

    /// Injects a custom [`DirLister`] for repository path completion in modals.
    pub fn set_dir_lister(&mut self, lister: Arc<dyn DirLister>) {
        self.dir_lister = lister;
    }

    /// Overrides the home directory used for `~` expansion in path completion.
    pub fn set_home_dir(&mut self, home: Option<PathBuf>) {
        self.home_dir = home;
    }

    /// Configures the profile's `allowlist.repos` glob patterns used by path completion.
    pub fn set_allowlist_repos(&mut self, patterns: Vec<String>) {
        self.allowlist_repos = patterns;
    }

    /// Sets the multi-repo list for an existing project tab (used by `Ctrl-a r` and `Ctrl-r`).
    pub fn set_project_repos(&mut self, project: &ProjectId, repos: Vec<RepoDraft>) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| &t.config.id == project) {
            tab.repos = repos;
        }
        let synced_repos = if self.request_focused && self.request_repo_selector.is_none() {
            self.active_tab()
                .filter(|tab| &tab.config.id == project)
                .map(TabEntry::repo_names)
        } else {
            None
        };
        if let Some(names) = synced_repos {
            self.request_selected_repos = names;
        }
    }

    pub fn set_status_notice(&mut self, msg: impl Into<String>) {
        self.status_notice = Some(sanitize_inline(&msg.into()));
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

    fn project_modal_mut(&mut self) -> Option<&mut ProjectModalState> {
        match &mut self.modal {
            Some(ModalState::CreateProject { modal })
            | Some(ModalState::EditProjectRepos { modal }) => Some(modal.as_mut()),
            _ => None,
        }
    }

    /// Sets a general error message on the active project create/edit modal.
    pub fn set_create_project_error(&mut self, msg: impl Into<String>) {
        self.set_project_modal_error(msg);
    }

    /// Sets a general runner-reported error on the active project create/edit modal.
    pub fn set_project_modal_error(&mut self, msg: impl Into<String>) {
        let clean = sanitize_inline(&msg.into());
        if let Some(modal) = self.project_modal_mut() {
            modal.error = Some(clean);
        }
    }

    /// Sets a runner-reported error on a specific repo row index in the project modal.
    pub fn set_project_modal_row_error(&mut self, row: usize, msg: impl Into<String>) {
        let clean = sanitize_inline(&msg.into());
        if let Some(modal) = self.project_modal_mut() {
            modal.set_row_error(row, clean);
        }
    }

    /// Sets a runner-reported error on the repo row matching `repo_name` (or general error if absent).
    pub fn set_project_modal_repo_error(&mut self, repo_name: &str, msg: impl Into<String>) {
        let clean = sanitize_inline(&msg.into());
        if let Some(modal) = self.project_modal_mut() {
            modal.set_repo_error(repo_name, clean);
        }
    }

    /// Applies both an optional general error and multiple per-row errors to the project modal.
    pub fn set_project_modal_errors(
        &mut self,
        general: Option<String>,
        per_row: Vec<(usize, String)>,
    ) {
        if let Some(modal) = self.project_modal_mut() {
            modal.clear_errors();
            modal.error = general.map(|m| sanitize_inline(&m));
            for (row, msg) in per_row {
                modal.set_row_error(row, sanitize_inline(&msg));
            }
        }
    }

    /// Clears all general and per-row errors on the active project modal.
    pub fn clear_project_modal_errors(&mut self) {
        if let Some(modal) = self.project_modal_mut() {
            modal.clear_errors();
        }
    }

    /// Receives the result of a `UiCommand::JiraList` fetch from the runner (§11.6).
    pub fn set_jira_issues(&mut self, res: std::result::Result<Vec<JiraIssueSummary>, String>) {
        match res {
            Ok(issues) => {
                let sanitized: Vec<JiraIssueSummary> =
                    issues.iter().map(JiraIssueSummary::sanitized).collect();
                self.jira_cache = Some((Instant::now(), sanitized.clone()));
                if let Some(ModalState::Jira(panel)) = &mut self.modal {
                    panel.issues = sanitized;
                    panel.loading = false;
                    panel.error = None;
                    panel.clamp_selection();
                }
            }
            Err(err) => {
                let clean = sanitize_inline(&err);
                if let Some(ModalState::Jira(panel)) = &mut self.modal {
                    panel.loading = false;
                    panel.error = Some(clean);
                }
            }
        }
    }

    /// Receives the result of a `UiCommand::JiraFetch` fetch from the runner (§11.6).
    pub fn set_jira_issue(&mut self, res: std::result::Result<JiraIssue, String>) {
        match res {
            Ok(issue) => {
                let clean = issue.sanitized();
                self.last_jira_preview = Some(clean.clone());
                if let Some(ModalState::Jira(panel)) = &mut self.modal {
                    if let JiraView::Preview {
                        issue: slot,
                        loading,
                        error,
                        scroll,
                        ..
                    } = &mut panel.view
                    {
                        *slot = Some(Box::new(clean));
                        *loading = false;
                        *error = None;
                        *scroll = 0;
                    }
                }
            }
            Err(err) => {
                let clean = sanitize_inline(&err);
                if let Some(ModalState::Jira(panel)) = &mut self.modal {
                    if let JiraView::Preview { loading, error, .. } = &mut panel.view {
                        *loading = false;
                        *error = Some(clean);
                    }
                }
            }
        }
    }

    /// Focuses PEDIDO on the active tab prefilled with `Ticket <key>` and ticket field set.
    pub fn open_request_with_ticket(&mut self, key: impl Into<String>) {
        let clean = sanitize_inline(&key.into());
        self.open_request_for_active_tab();
        self.request_input = format!("Ticket {clean}");
        self.request_ticket = clean;
    }

    /// Synchronizes the open project list with `projects` (preserving existing views) and focuses
    /// `focus_id`. If the project was created from a Jira ticket (`n`), opens PEDIDO prefilled.
    pub fn refresh_projects_and_focus(
        &mut self,
        projects: Vec<ProjectConfig>,
        focus_id: &ProjectId,
    ) {
        for cfg in projects {
            if let Some(existing) = self.tabs.iter_mut().find(|t| t.config.id == cfg.id) {
                let single_default = existing.repos.len() <= 1;
                existing.config = cfg;
                if single_default || existing.config.repos.is_some() {
                    existing.repos = default_repos_from_config(&existing.config);
                }
            } else {
                let id = cfg.id.clone();
                let repos = default_repos_from_config(&cfg);
                self.tabs.push(TabEntry {
                    config: cfg,
                    repos,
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

        if let Some(ticket_key) = self.pending_jira_ticket.take() {
            if self.active_tab().is_some() {
                self.open_request_with_ticket(ticket_key);
            }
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

    fn open_request_for_active_tab(&mut self) {
        self.request_focused = true;
        self.request_ticket_focused = false;
        self.request_repo_selector = None;
        self.request_error = None;
        self.status_notice = None;
        self.request_selected_repos = self
            .active_tab()
            .map(TabEntry::repo_names)
            .unwrap_or_default();
    }

    fn clear_request_state(&mut self) {
        self.request_focused = false;
        self.request_input.clear();
        self.request_ticket.clear();
        self.request_ticket_focused = false;
        self.request_selected_repos.clear();
        self.request_repo_selector = None;
        self.request_error = None;
    }

    fn open_repo_selector(&mut self) {
        let all_repos = self
            .active_tab()
            .map(TabEntry::repo_names)
            .unwrap_or_default();
        if all_repos.is_empty() {
            self.request_error = Some("el proyecto no tiene repos configurados".to_owned());
            return;
        }
        self.request_error = None;
        self.request_repo_selector = Some(RepoSelectorState::new(
            all_repos,
            &self.request_selected_repos,
        ));
    }

    pub fn handle_request_key(&mut self, key: KeyEvent) {
        if !self.request_focused {
            return;
        }

        if let Some(mut selector) = self.request_repo_selector.take() {
            let no_mods = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Esc => {}
                KeyCode::Up => {
                    selector.move_up();
                    self.request_repo_selector = Some(selector);
                }
                KeyCode::Down => {
                    selector.move_down();
                    self.request_repo_selector = Some(selector);
                }
                KeyCode::Char('k') if no_mods => {
                    selector.move_up();
                    self.request_repo_selector = Some(selector);
                }
                KeyCode::Char('j') if no_mods => {
                    selector.move_down();
                    self.request_repo_selector = Some(selector);
                }
                KeyCode::Char(' ') if no_mods => {
                    selector.toggle_current();
                    self.request_repo_selector = Some(selector);
                }
                KeyCode::Enter => {
                    let chosen = selector.selected_names();
                    if chosen.is_empty() {
                        selector.error = Some("elegí al menos un repo".to_owned());
                        self.request_repo_selector = Some(selector);
                    } else {
                        self.request_selected_repos = chosen;
                    }
                }
                _ => {
                    self.request_repo_selector = Some(selector);
                }
            }
            return;
        }

        if self.request_ticket_focused {
            match key.code {
                KeyCode::Esc => {
                    self.request_ticket_focused = false;
                    self.request_error = None;
                }
                KeyCode::Enter | KeyCode::Tab => {
                    self.try_leave_ticket_field();
                }
                KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.try_leave_ticket_field();
                }
                KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.try_leave_ticket_field() {
                        self.open_repo_selector();
                    }
                }
                KeyCode::Backspace => {
                    self.request_ticket.pop();
                    self.request_error = None;
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.request_ticket.push(c);
                    self.request_error = None;
                }
                _ => {}
            }
            return;
        }

        match key.code {
            KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.request_ticket_focused = true;
                self.request_error = None;
            }
            KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_repo_selector();
            }
            KeyCode::Esc => {
                self.clear_request_state();
            }
            KeyCode::Backspace => {
                self.request_input.pop();
                self.request_error = None;
            }
            KeyCode::Enter => {
                let text = self.request_input.trim().to_owned();
                if text.is_empty() {
                    self.clear_request_state();
                    return;
                }
                let ticket_trimmed = self.request_ticket.trim();
                let ticket = if ticket_trimmed.is_empty() {
                    None
                } else if is_valid_ticket_key(ticket_trimmed) {
                    Some(ticket_trimmed.to_owned())
                } else {
                    self.request_error =
                        Some("ticket inválido (formato esperado: PROJ-123)".to_owned());
                    return;
                };

                let Some((project, tab_repos)) = self
                    .active_tab()
                    .map(|t| (t.config.id.clone(), t.repo_names()))
                else {
                    self.clear_request_state();
                    return;
                };

                let selected: Vec<String> = self
                    .request_selected_repos
                    .iter()
                    .filter(|r| tab_repos.contains(r))
                    .cloned()
                    .collect();
                let repos = if selected.is_empty() {
                    tab_repos
                } else {
                    selected
                };

                self.clear_request_state();
                self.pending_commands.push(UiCommand::SubmitRequest {
                    project,
                    text,
                    ticket,
                    repos,
                });
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                self.request_input.push(c);
                self.request_error = None;
            }
            _ => {}
        }
    }

    fn try_leave_ticket_field(&mut self) -> bool {
        let trimmed = self.request_ticket.trim().to_owned();
        if trimmed.is_empty() {
            self.request_ticket.clear();
            self.request_ticket_focused = false;
            self.request_error = None;
            true
        } else if is_valid_ticket_key(&trimmed) {
            self.request_ticket = trimmed;
            self.request_ticket_focused = false;
            self.request_error = None;
            true
        } else {
            self.request_error = Some("ticket inválido (formato esperado: PROJ-123)".to_owned());
            false
        }
    }

    fn build_picker_items(&self) -> Vec<PickerItem> {
        self.tabs
            .iter()
            .map(|tab| PickerItem {
                id: tab.config.id.clone(),
                name: tab.config.name.clone(),
                repo: tab.config.primary_repo().path,
                badge: tab.view.badge,
                tokens: tab.view.tokens.job_tokens,
            })
            .collect()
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
                let items = self.build_picker_items();
                self.modal = Some(ModalState::Picker(ProjectPicker::new(items)));
            }
            Action::CreateProject => {
                self.pending_jira_ticket = None;
                self.modal = Some(ModalState::CreateProject {
                    modal: Box::new(ProjectModalState::new_create(None)),
                });
            }
            Action::EditProjectRepos => {
                if let Some(tab) = self.active_tab() {
                    let modal = ProjectModalState::new_edit_repos(
                        tab.config.id.clone(),
                        tab.config.name.clone(),
                        &tab.repos,
                    );
                    self.modal = Some(ModalState::EditProjectRepos {
                        modal: Box::new(modal),
                    });
                } else {
                    self.set_status_notice("sin proyecto activo para editar repos");
                }
            }
            Action::OpenJira => {
                if self.profile != Profile::Work {
                    self.set_status_notice("Jira solo en perfil work");
                    return;
                }
                let cached = self.jira_cache.as_ref().and_then(|(at, issues)| {
                    (Instant::now().saturating_duration_since(*at) < JIRA_CACHE_TTL)
                        .then(|| issues.clone())
                });
                match cached {
                    Some(issues) => {
                        let panel = JiraPanelState::new(issues, false);
                        self.modal = Some(ModalState::Jira(Box::new(panel)));
                    }
                    None => {
                        let panel = JiraPanelState::new(Vec::new(), true);
                        self.modal = Some(ModalState::Jira(Box::new(panel)));
                        self.pending_commands.push(UiCommand::JiraList);
                    }
                }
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
        if key.modifiers != KeyModifiers::NONE {
            return;
        }
        match key.code {
            KeyCode::Char('i') => {
                if self.active_tab().is_some() {
                    self.open_request_for_active_tab();
                }
            }
            KeyCode::Enter => {
                if self.active_tab().is_some() && self.focused_approval().is_none() {
                    self.open_request_for_active_tab();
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

    pub fn handle_modal_key(&mut self, key: KeyEvent) {
        let Some(modal) = self.modal.take() else {
            return;
        };

        let mut modal = match modal {
            ModalState::CreateProject { modal: pm } => {
                self.handle_project_modal_key(pm, false, key);
                return;
            }
            ModalState::EditProjectRepos { modal: pm } => {
                self.handle_project_modal_key(pm, true, key);
                return;
            }
            ModalState::Jira(panel) => {
                self.handle_jira_modal_key(panel, key);
                return;
            }
            other => other,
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

    fn handle_project_modal_key(
        &mut self,
        mut modal: Box<ProjectModalState>,
        is_edit: bool,
        key: KeyEvent,
    ) {
        let put_back = |app: &mut App, m: Box<ProjectModalState>| {
            app.modal = Some(if is_edit {
                ModalState::EditProjectRepos { modal: m }
            } else {
                ModalState::CreateProject { modal: m }
            });
        };

        if modal.confirm_remove_row.is_some() {
            let no_mods = !key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT);
            match key.code {
                KeyCode::Char('y' | 'Y' | 's' | 'S') if no_mods => {
                    modal.confirm_remove();
                }
                KeyCode::Enter => {
                    modal.confirm_remove();
                }
                KeyCode::Char('n' | 'N') if no_mods => {
                    modal.cancel_remove();
                }
                KeyCode::Esc => {
                    modal.cancel_remove();
                }
                _ => {}
            }
            put_back(self, modal);
            return;
        }

        let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let has_alt = key.modifiers.contains(KeyModifiers::ALT);

        match key.code {
            KeyCode::Esc => {
                self.pending_jira_ticket = None;
                return;
            }
            KeyCode::Up => {
                modal.move_prev();
            }
            KeyCode::Down => {
                modal.move_next();
            }
            KeyCode::Tab => {
                if modal.is_on_path_field() {
                    modal.complete_focused_path(
                        true,
                        self.dir_lister.as_ref(),
                        self.home_dir.as_deref(),
                        &self.allowlist_repos,
                    );
                } else {
                    modal.move_next();
                }
            }
            KeyCode::BackTab => {
                if modal.is_on_path_field() {
                    modal.complete_focused_path(
                        false,
                        self.dir_lister.as_ref(),
                        self.home_dir.as_deref(),
                        &self.allowlist_repos,
                    );
                } else {
                    modal.move_prev();
                }
            }
            KeyCode::Char('n') if has_ctrl => {
                modal.add_repo_row();
            }
            KeyCode::Char('d') if has_ctrl => {
                modal.request_remove_focused_row();
            }
            KeyCode::Char('p') if has_ctrl || has_alt => {
                modal.mark_focused_primary();
            }
            KeyCode::Backspace => {
                modal.pop_char(self.dir_lister.as_ref(), self.home_dir.as_deref());
            }
            KeyCode::Enter => {
                if let Some(cmd) = validate_and_build_project_command(&mut modal) {
                    self.pending_commands.push(cmd);
                }
            }
            KeyCode::Char(c) if !has_ctrl && !has_alt => {
                modal.push_char(c, self.dir_lister.as_ref(), self.home_dir.as_deref());
            }
            _ => {}
        }

        put_back(self, modal);
    }

    fn handle_jira_modal_key(&mut self, mut panel: Box<JiraPanelState>, key: KeyEvent) {
        let has_ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let has_alt = key.modifiers.contains(KeyModifiers::ALT);

        enum Transition {
            Keep,
            Close,
            OpenCreateProject(String),
            OpenRequestForProject {
                target_id: ProjectId,
                ticket_key: String,
            },
            EnterPickProject(String),
            ReturnToList,
            ReturnToPreview(String),
        }

        let transition = match &mut panel.view {
            JiraView::List => match key.code {
                KeyCode::Esc => Transition::Close,
                KeyCode::Up => {
                    panel.move_up();
                    Transition::Keep
                }
                KeyCode::Down => {
                    panel.move_down();
                    Transition::Keep
                }
                KeyCode::Backspace => {
                    panel.pop_char();
                    Transition::Keep
                }
                KeyCode::Char('r') if has_ctrl || (!has_alt && panel.query.is_empty()) => {
                    panel.loading = true;
                    panel.error = None;
                    self.pending_commands.push(UiCommand::JiraList);
                    Transition::Keep
                }
                KeyCode::Enter => {
                    if let Some(issue) = panel.selected_issue().cloned() {
                        let issue_key = issue.key.clone();
                        panel.view = JiraView::Preview {
                            key: issue_key.clone(),
                            fallback_summary: issue.summary,
                            issue: None,
                            loading: true,
                            error: None,
                            scroll: 0,
                        };
                        self.pending_commands
                            .push(UiCommand::JiraFetch { key: issue_key });
                    }
                    Transition::Keep
                }
                KeyCode::Char(c) if !has_ctrl && !has_alt => {
                    panel.push_char(c);
                    Transition::Keep
                }
                _ => Transition::Keep,
            },
            JiraView::Preview {
                key: ticket_key,
                loading,
                error,
                scroll,
                ..
            } => match key.code {
                KeyCode::Esc => Transition::ReturnToList,
                KeyCode::Up => {
                    *scroll = scroll.saturating_sub(1);
                    Transition::Keep
                }
                KeyCode::Down => {
                    *scroll = scroll.saturating_add(1);
                    Transition::Keep
                }
                KeyCode::Char('r') if !has_ctrl && !has_alt => {
                    *loading = true;
                    *error = None;
                    self.pending_commands.push(UiCommand::JiraFetch {
                        key: ticket_key.clone(),
                    });
                    Transition::Keep
                }
                KeyCode::Char('n') if !has_ctrl && !has_alt => {
                    Transition::OpenCreateProject(ticket_key.clone())
                }
                KeyCode::Char('p') if !has_ctrl && !has_alt => {
                    if self.tabs.is_empty() {
                        *error = Some("no hay proyectos; usá [n] para crear uno".to_owned());
                        Transition::Keep
                    } else {
                        Transition::EnterPickProject(ticket_key.clone())
                    }
                }
                _ => Transition::Keep,
            },
            JiraView::PickProject { ticket_key, picker } => match key.code {
                KeyCode::Esc => Transition::ReturnToPreview(ticket_key.clone()),
                KeyCode::Up => {
                    picker.move_up();
                    Transition::Keep
                }
                KeyCode::Down => {
                    picker.move_down();
                    Transition::Keep
                }
                KeyCode::Backspace => {
                    picker.pop_char();
                    Transition::Keep
                }
                KeyCode::Enter => match picker.selected_item().map(|item| item.id.clone()) {
                    Some(target_id) => Transition::OpenRequestForProject {
                        target_id,
                        ticket_key: ticket_key.clone(),
                    },
                    None => Transition::Keep,
                },
                KeyCode::Char(c) if !has_ctrl && !has_alt => {
                    picker.push_char(c);
                    Transition::Keep
                }
                _ => Transition::Keep,
            },
        };

        match transition {
            Transition::Keep => {
                self.modal = Some(ModalState::Jira(panel));
            }
            Transition::Close => {}
            Transition::ReturnToList => {
                panel.view = JiraView::List;
                self.modal = Some(ModalState::Jira(panel));
            }
            Transition::ReturnToPreview(ticket_key) => {
                let cached_issue = self
                    .last_jira_preview
                    .as_ref()
                    .filter(|i| i.key == ticket_key)
                    .cloned();
                let fallback = cached_issue
                    .as_ref()
                    .map(|i| i.summary.clone())
                    .unwrap_or_default();
                panel.view = JiraView::Preview {
                    key: ticket_key,
                    fallback_summary: fallback,
                    issue: cached_issue.map(Box::new),
                    loading: false,
                    error: None,
                    scroll: 0,
                };
                self.modal = Some(ModalState::Jira(panel));
            }
            Transition::EnterPickProject(ticket_key) => {
                let items = self.build_picker_items();
                panel.view = JiraView::PickProject {
                    ticket_key,
                    picker: ProjectPicker::new(items),
                };
                self.modal = Some(ModalState::Jira(panel));
            }
            Transition::OpenCreateProject(ticket_key) => {
                self.pending_jira_ticket = Some(ticket_key.clone());
                self.modal = Some(ModalState::CreateProject {
                    modal: Box::new(ProjectModalState::new_create(Some(ticket_key))),
                });
            }
            Transition::OpenRequestForProject {
                target_id,
                ticket_key,
            } => {
                if let Some(idx) = self.tabs.iter().position(|t| t.config.id == target_id) {
                    self.apply(Action::GoTo(idx));
                }
                self.open_request_with_ticket(ticket_key);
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
            self.clear_request_state();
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

        let req_state = RequestViewState {
            tab: active_tab,
            focused: self.request_focused,
            input: &self.request_input,
            ticket: &self.request_ticket,
            ticket_focused: self.request_ticket_focused,
            selected_repos: &self.request_selected_repos,
            error: self.request_error.as_deref(),
            status_notice: self.status_notice.as_deref(),
        };

        if self.zoom {
            if self.request_focused {
                let zoomed_rows = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Min(4), Constraint::Length(3)])
                    .split(rows[1]);
                widgets::log::render_log(f, zoomed_rows[0], active_tab, true, &self.theme);
                widgets::request::render_request(f, zoomed_rows[1], &req_state, &self.theme);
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
            widgets::request::render_request(f, right[2], &req_state, &self.theme);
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
        } else if self.request_focused {
            if let Some(selector) = &self.request_repo_selector {
                widgets::request::render_repo_selector(f, area, selector, &self.theme);
            }
        }
    }
}

fn validate_and_build_project_command(modal: &mut ProjectModalState) -> Option<UiCommand> {
    modal.clear_errors();
    let mut has_error = false;

    let id_trimmed = modal.id.trim().to_owned();
    if matches!(modal.mode, ProjectModalMode::Create) {
        if id_trimmed.is_empty() {
            modal.error = Some("el id del proyecto no puede estar vacío".to_owned());
            has_error = true;
        } else if ProjectId::new(&id_trimmed).is_err() {
            modal.error = Some(format!(
                "id inválido '{id_trimmed}': usar minúsculas, números y '-' (ej: mi-app)"
            ));
            has_error = true;
        }
    }

    if modal.repos.is_empty() {
        modal.error = Some("el proyecto debe tener al menos un repo".to_owned());
        return None;
    }
    if modal.repos.len() > MAX_REPOS_PER_PROJECT {
        modal.error = Some(format!("máximo {MAX_REPOS_PER_PROJECT} repos por proyecto"));
        return None;
    }

    let mut used_names: Vec<String> = Vec::with_capacity(modal.repos.len());
    let mut drafts: Vec<RepoDraft> = Vec::with_capacity(modal.repos.len());

    for row in &mut modal.repos {
        let path_trimmed = row.path.trim().to_owned();
        if path_trimmed.is_empty() {
            row.error = Some("la ruta del repo no puede estar vacía".to_owned());
            has_error = true;
            continue;
        }

        let name_trimmed = row.name.trim().to_owned();
        let resolved_name = if name_trimmed.is_empty() {
            suggest_repo_name(&path_trimmed, &used_names).unwrap_or_default()
        } else {
            name_trimmed
        };

        if !is_valid_repo_name(&resolved_name) {
            row.error = Some(format!(
                "nombre inválido '{resolved_name}': usar [a-z0-9-] (máx 31)"
            ));
            has_error = true;
            continue;
        }

        if used_names.contains(&resolved_name) {
            row.error = Some(format!("nombre de repo duplicado '{resolved_name}'"));
            has_error = true;
            continue;
        }

        used_names.push(resolved_name.clone());
        drafts.push(RepoDraft {
            name: resolved_name,
            path: path_trimmed,
            primary: row.primary,
            check: split_check_argv(&row.check),
        });
    }

    if has_error {
        return None;
    }

    if !drafts.is_empty() && !drafts.iter().any(|r| r.primary) {
        drafts[0].primary = true;
    }

    match &modal.mode {
        ProjectModalMode::Create => {
            let name_trimmed = modal.name.trim();
            let opt_name = if name_trimmed.is_empty() {
                None
            } else {
                Some(name_trimmed.to_owned())
            };
            Some(UiCommand::CreateProject {
                id: id_trimmed,
                name: opt_name,
                repos: drafts,
            })
        }
        ProjectModalMode::EditRepos(project) => Some(UiCommand::UpdateProjectRepos {
            project: project.clone(),
            repos: drafts,
        }),
    }
}
