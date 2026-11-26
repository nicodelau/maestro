use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use maestro_core::{Profile, ProjectConfig, ProjectId, Theme};
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::Frame;

use crate::keymap::Action;
use crate::picker::{PickerItem, ProjectPicker};
use crate::projection::ProjectView;
use crate::session::{Session, SESSION_VERSION};
use crate::theme::ResolvedTheme;
use crate::widgets;

#[derive(Debug, Clone)]
pub struct TabEntry {
    pub config: ProjectConfig,
    pub view: ProjectView,
}

#[derive(Debug, Clone)]
pub enum ModalState {
    Picker(ProjectPicker),
    CreateProject { name: String, repo: String },
    Rename { project: ProjectId, input: String },
    ConfirmClose { project: ProjectId },
    ConfirmQuit,
}

/// Root TUI application state.
#[derive(Debug, Clone)]
pub struct App {
    pub profile: Profile,
    pub theme: ResolvedTheme,
    pub tabs: Vec<TabEntry>,
    pub active: usize,
    pub last: Option<usize>,
    pub zoom: bool,
    pub modal: Option<ModalState>,
    pub should_quit: bool,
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
            .map(|(config, view)| TabEntry { config, view })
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
        }
    }

    pub fn active_tab(&self) -> Option<&TabEntry> {
        self.tabs.get(self.active)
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
                    name: String::new(),
                    repo: String::new(),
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
            Action::SendLiteralCtrlA | Action::Passthrough(_) | Action::None => {}
        }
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

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),
                Constraint::Min(8),
                Constraint::Length(2),
                Constraint::Length(1),
            ])
            .split(inner);

        widgets::tabs::render_tabs(f, rows[0], &self.tabs, self.active, &self.theme);

        let active_tab = self.active_tab();
        if self.zoom {
            widgets::log::render_log(f, rows[1], active_tab, true, &self.theme);
        } else {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(30), Constraint::Min(20)])
                .split(rows[1]);

            let left = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(13), Constraint::Min(4)])
                .split(cols[0]);

            let right = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(6), Constraint::Min(4)])
                .split(cols[1]);

            widgets::agents::render_agents(f, left[0], active_tab, &self.theme);
            widgets::tokens::render_tokens(f, left[1], active_tab, &self.theme);
            widgets::workflow::render_workflow(f, right[0], active_tab, &self.theme);
            widgets::log::render_log(f, right[1], active_tab, false, &self.theme);
        }

        widgets::approvals::render_approvals(f, rows[2], &self.tabs, self.active, &self.theme);
        widgets::frame::render_footer(f, rows[3], self.zoom, &self.theme);

        if let Some(modal) = &self.modal {
            widgets::dialogs::render_modal(f, area, modal, &self.theme);
        }
    }
}
