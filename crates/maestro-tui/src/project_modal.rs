use std::path::Path;

use maestro_core::ProjectId;

use crate::commands::RepoDraft;
use crate::pathcomplete::{
    complete, complete_prev, inspect_path, suggest_project_id, suggest_repo_name, Completion,
    CompletionState, DirLister, PathStatus,
};

/// Maximum repositories allowed per project (spec 0004 §2.1, §11.2).
pub const MAX_REPOS_PER_PROJECT: usize = 8;

/// Whether the project modal creates a new project (`Ctrl-a c`) or edits repos (`Ctrl-a r`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectModalMode {
    Create,
    EditRepos(ProjectId),
}

/// Editable fields within a single repository row (all repos are editable per §11.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoField {
    Name,
    Path,
    Check,
}

/// Current focus target inside [`ProjectModalState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectModalFocus {
    Id,
    Name,
    Repo { row: usize, field: RepoField },
}

/// Editable draft state for a single repository row in the project modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoRowDraft {
    pub name: String,
    pub name_touched: bool,
    pub path: String,
    pub primary: bool,
    pub check: String,
    pub error: Option<String>,
    pub path_status: PathStatus,
}

impl RepoRowDraft {
    pub fn empty(primary: bool) -> Self {
        Self {
            name: String::new(),
            name_touched: false,
            path: String::new(),
            primary,
            check: String::new(),
            error: None,
            path_status: PathStatus::Empty,
        }
    }

    pub fn from_repo_draft(draft: &RepoDraft) -> Self {
        let check = draft
            .check
            .as_ref()
            .map(|argv| argv.join(" "))
            .unwrap_or_default();
        Self {
            name: draft.name.clone(),
            name_touched: !draft.name.is_empty(),
            path: draft.path.clone(),
            primary: draft.primary,
            check,
            error: None,
            path_status: PathStatus::Empty,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.name.trim().is_empty() && self.path.trim().is_empty() && self.check.trim().is_empty()
    }
}

/// State of the multi-repo project create/edit modal (§2.5, §11.1).
#[derive(Debug, Clone)]
pub struct ProjectModalState {
    pub mode: ProjectModalMode,
    pub id: String,
    pub id_touched: bool,
    pub name: String,
    pub repos: Vec<RepoRowDraft>,
    pub focus: ProjectModalFocus,
    pub error: Option<String>,
    pub confirm_remove_row: Option<usize>,
    pub completion: Option<Completion>,
    pub completion_state: CompletionState,
    pub from_jira_ticket: Option<String>,
}

impl ProjectModalState {
    pub fn new_create(from_jira_ticket: Option<String>) -> Self {
        Self {
            mode: ProjectModalMode::Create,
            id: String::new(),
            id_touched: false,
            name: String::new(),
            repos: vec![RepoRowDraft::empty(true)],
            focus: ProjectModalFocus::Id,
            error: None,
            confirm_remove_row: None,
            completion: None,
            completion_state: CompletionState::new(),
            from_jira_ticket,
        }
    }

    pub fn new_edit_repos(project: ProjectId, project_name: String, repos: &[RepoDraft]) -> Self {
        let mut rows: Vec<RepoRowDraft> = repos.iter().map(RepoRowDraft::from_repo_draft).collect();
        if rows.is_empty() {
            rows.push(RepoRowDraft::empty(true));
        } else if !rows.iter().any(|r| r.primary) {
            rows[0].primary = true;
        }
        Self {
            id: project.as_str().to_owned(),
            id_touched: true,
            name: project_name,
            mode: ProjectModalMode::EditRepos(project),
            repos: rows,
            focus: ProjectModalFocus::Repo {
                row: 0,
                field: RepoField::Path,
            },
            error: None,
            confirm_remove_row: None,
            completion: None,
            completion_state: CompletionState::new(),
            from_jira_ticket: None,
        }
    }

    pub fn focused_repo_row(&self) -> Option<usize> {
        match self.focus {
            ProjectModalFocus::Repo { row, .. } => Some(row),
            ProjectModalFocus::Id | ProjectModalFocus::Name => None,
        }
    }

    pub fn is_on_path_field(&self) -> bool {
        matches!(
            self.focus,
            ProjectModalFocus::Repo {
                field: RepoField::Path,
                ..
            }
        )
    }

    pub fn move_next(&mut self) {
        self.clear_completion_popup();
        let row_count = self.repos.len();
        self.focus = match self.focus {
            ProjectModalFocus::Id => ProjectModalFocus::Name,
            ProjectModalFocus::Name => {
                if row_count > 0 {
                    ProjectModalFocus::Repo {
                        row: 0,
                        field: RepoField::Name,
                    }
                } else {
                    ProjectModalFocus::Id
                }
            }
            ProjectModalFocus::Repo { row, field } => match field {
                RepoField::Name => ProjectModalFocus::Repo {
                    row,
                    field: RepoField::Path,
                },
                RepoField::Path => ProjectModalFocus::Repo {
                    row,
                    field: RepoField::Check,
                },
                RepoField::Check => {
                    if row + 1 < row_count {
                        ProjectModalFocus::Repo {
                            row: row + 1,
                            field: RepoField::Name,
                        }
                    } else if matches!(self.mode, ProjectModalMode::Create) {
                        ProjectModalFocus::Id
                    } else {
                        ProjectModalFocus::Repo {
                            row: 0,
                            field: RepoField::Name,
                        }
                    }
                }
            },
        };
    }

    pub fn move_prev(&mut self) {
        self.clear_completion_popup();
        let row_count = self.repos.len();
        self.focus = match self.focus {
            ProjectModalFocus::Id => {
                if row_count > 0 {
                    ProjectModalFocus::Repo {
                        row: row_count - 1,
                        field: RepoField::Check,
                    }
                } else {
                    ProjectModalFocus::Name
                }
            }
            ProjectModalFocus::Name => ProjectModalFocus::Id,
            ProjectModalFocus::Repo { row, field } => match field {
                RepoField::Check => ProjectModalFocus::Repo {
                    row,
                    field: RepoField::Path,
                },
                RepoField::Path => ProjectModalFocus::Repo {
                    row,
                    field: RepoField::Name,
                },
                RepoField::Name => {
                    if row > 0 {
                        ProjectModalFocus::Repo {
                            row: row - 1,
                            field: RepoField::Check,
                        }
                    } else if matches!(self.mode, ProjectModalMode::Create) {
                        ProjectModalFocus::Name
                    } else if row_count > 0 {
                        ProjectModalFocus::Repo {
                            row: row_count - 1,
                            field: RepoField::Check,
                        }
                    } else {
                        ProjectModalFocus::Repo {
                            row: 0,
                            field: RepoField::Name,
                        }
                    }
                }
            },
        };
    }

    pub fn add_repo_row(&mut self) {
        self.clear_completion_popup();
        if self.repos.len() >= MAX_REPOS_PER_PROJECT {
            self.error = Some(format!("máximo {MAX_REPOS_PER_PROJECT} repos por proyecto"));
            return;
        }
        let primary = self.repos.is_empty();
        self.repos.push(RepoRowDraft::empty(primary));
        let new_row = self.repos.len() - 1;
        self.focus = ProjectModalFocus::Repo {
            row: new_row,
            field: RepoField::Path,
        };
        self.error = None;
    }

    /// Attempts to remove the focused repo row; prompts for confirmation if non-empty.
    pub fn request_remove_focused_row(&mut self) {
        self.clear_completion_popup();
        let Some(row) = self.focused_repo_row() else {
            return;
        };
        if self.repos.len() <= 1 {
            self.error = Some("el proyecto debe tener al menos un repo".to_owned());
            return;
        }
        if let Some(draft) = self.repos.get(row) {
            if draft.is_empty() {
                self.remove_row_unchecked(row);
            } else {
                self.confirm_remove_row = Some(row);
                self.error = None;
            }
        }
    }

    pub fn confirm_remove(&mut self) {
        if let Some(row) = self.confirm_remove_row.take() {
            if self.repos.len() > 1 && row < self.repos.len() {
                self.remove_row_unchecked(row);
            }
        }
    }

    pub fn cancel_remove(&mut self) {
        self.confirm_remove_row = None;
    }

    fn remove_row_unchecked(&mut self, row: usize) {
        let was_primary = self.repos[row].primary;
        self.repos.remove(row);
        if was_primary {
            if let Some(first) = self.repos.first_mut() {
                first.primary = true;
            }
        }
        let new_row = row.min(self.repos.len().saturating_sub(1));
        self.focus = ProjectModalFocus::Repo {
            row: new_row,
            field: RepoField::Path,
        };
        self.error = None;
    }

    pub fn mark_focused_primary(&mut self) {
        let Some(target) = self.focused_repo_row() else {
            return;
        };
        if target >= self.repos.len() {
            return;
        }
        for (idx, repo) in self.repos.iter_mut().enumerate() {
            repo.primary = idx == target;
        }
        self.error = None;
    }

    pub fn push_char(&mut self, c: char, fs: &dyn DirLister, home: Option<&Path>) {
        self.clear_completion_popup();
        self.error = None;
        match self.focus {
            ProjectModalFocus::Id => {
                self.id.push(c);
                self.id_touched = true;
            }
            ProjectModalFocus::Name => {
                self.name.push(c);
            }
            ProjectModalFocus::Repo { row, field } => {
                if let Some(r) = self.repos.get_mut(row) {
                    r.error = None;
                    match field {
                        RepoField::Name => {
                            r.name.push(c);
                            r.name_touched = true;
                        }
                        RepoField::Path => {
                            r.path.push(c);
                            r.path_status = inspect_path(&r.path, fs, home);
                            self.apply_auto_suggestions(row);
                        }
                        RepoField::Check => {
                            r.check.push(c);
                        }
                    }
                }
            }
        }
    }

    pub fn pop_char(&mut self, fs: &dyn DirLister, home: Option<&Path>) {
        self.clear_completion_popup();
        self.error = None;
        match self.focus {
            ProjectModalFocus::Id => {
                self.id.pop();
                self.id_touched = !self.id.is_empty();
            }
            ProjectModalFocus::Name => {
                self.name.pop();
            }
            ProjectModalFocus::Repo { row, field } => {
                if let Some(r) = self.repos.get_mut(row) {
                    r.error = None;
                    match field {
                        RepoField::Name => {
                            r.name.pop();
                            r.name_touched = !r.name.is_empty();
                        }
                        RepoField::Path => {
                            r.path.pop();
                            r.path_status = inspect_path(&r.path, fs, home);
                            self.apply_auto_suggestions(row);
                        }
                        RepoField::Check => {
                            r.check.pop();
                        }
                    }
                }
            }
        }
    }

    /// Runs `Tab` (forward) or `Shift-Tab` (backward) completion on the focused path field.
    pub fn complete_focused_path(
        &mut self,
        forward: bool,
        fs: &dyn DirLister,
        home: Option<&Path>,
        allow_bases: &[String],
    ) {
        let ProjectModalFocus::Repo {
            row,
            field: RepoField::Path,
        } = self.focus
        else {
            return;
        };
        let Some(current_path) = self.repos.get(row).map(|r| r.path.clone()) else {
            return;
        };

        let result = if forward {
            complete(
                &current_path,
                &mut self.completion_state,
                fs,
                home,
                allow_bases,
            )
        } else {
            complete_prev(
                &current_path,
                &mut self.completion_state,
                fs,
                home,
                allow_bases,
            )
        };

        if let Some(r) = self.repos.get_mut(row) {
            r.path = result.value.clone();
            r.path_status = result.status.clone();
            r.error = None;
        }
        self.error = None;
        self.completion = Some(result);
        self.apply_auto_suggestions(row);
    }

    pub fn clear_completion_popup(&mut self) {
        self.completion = None;
        self.completion_state.reset();
    }

    fn apply_auto_suggestions(&mut self, row: usize) {
        let Some(path) = self.repos.get(row).map(|r| r.path.clone()) else {
            return;
        };
        if path.trim().is_empty() {
            return;
        }

        let existing_names: Vec<String> = self
            .repos
            .iter()
            .enumerate()
            .filter(|(idx, _)| *idx != row)
            .map(|(_, r)| r.name.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();

        if let Some(r) = self.repos.get_mut(row) {
            if !r.name_touched {
                if let Some(suggested) = suggest_repo_name(&path, &existing_names) {
                    r.name = suggested;
                }
            }
        }

        if matches!(self.mode, ProjectModalMode::Create) && row == 0 && !self.id_touched {
            if let Some(suggested_id) = suggest_project_id(&path) {
                self.id = suggested_id;
            }
        }
    }

    pub fn clear_errors(&mut self) {
        self.error = None;
        for row in &mut self.repos {
            row.error = None;
        }
    }

    pub fn set_row_error(&mut self, row: usize, msg: impl Into<String>) {
        if let Some(r) = self.repos.get_mut(row) {
            r.error = Some(msg.into());
        } else {
            self.error = Some(msg.into());
        }
    }

    pub fn set_repo_error(&mut self, repo_name: &str, msg: impl Into<String>) {
        if let Some(r) = self.repos.iter_mut().find(|r| r.name.trim() == repo_name) {
            r.error = Some(msg.into());
        } else {
            self.error = Some(msg.into());
        }
    }
}

/// Validates a repository role/name against `^[a-z0-9][a-z0-9-]{0,30}$` (§2.1).
pub fn is_valid_repo_name(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() || bytes.len() > 31 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
