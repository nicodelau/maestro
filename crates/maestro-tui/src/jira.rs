use std::time::Duration;

use crate::picker::{fuzzy_match, ProjectPicker};
use crate::preview::strip_ansi;

/// In-memory cache TTL for Jira issue lists (§4.2).
pub const JIRA_CACHE_TTL: Duration = Duration::from_secs(300);

/// Summary row shown in the TUI Jira issue panel (§11.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JiraIssueSummary {
    pub key: String,
    pub kind: String,
    pub status: String,
    pub priority: String,
    pub summary: String,
    pub updated: String,
}

impl JiraIssueSummary {
    /// Returns a copy with ANSI escape sequences and control characters removed (E12).
    pub fn sanitized(&self) -> Self {
        Self {
            key: sanitize_inline(&self.key),
            kind: sanitize_inline(&self.kind),
            status: sanitize_inline(&self.status),
            priority: sanitize_inline(&self.priority),
            summary: sanitize_inline(&self.summary),
            updated: sanitize_inline(&self.updated),
        }
    }
}

/// Full Jira issue detail shown in the TUI preview pane (§11.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JiraIssue {
    pub key: String,
    pub summary: String,
    pub description_md: String,
    pub acceptance_md: Option<String>,
}

impl JiraIssue {
    /// Returns a copy with ANSI escape sequences and control characters removed (E12).
    pub fn sanitized(&self) -> Self {
        Self {
            key: sanitize_inline(&self.key),
            summary: sanitize_inline(&self.summary),
            description_md: sanitize_multiline(&self.description_md),
            acceptance_md: self.acceptance_md.as_deref().map(sanitize_multiline),
        }
    }
}

/// Active sub-view inside the `Ctrl-a j` Jira panel.
#[derive(Debug, Clone)]
pub enum JiraView {
    List,
    Preview {
        key: String,
        fallback_summary: String,
        issue: Option<Box<JiraIssue>>,
        loading: bool,
        error: Option<String>,
        scroll: usize,
    },
    PickProject {
        ticket_key: String,
        picker: ProjectPicker,
    },
}

/// State for the `Ctrl-a j` Jira modal panel (work profile only).
#[derive(Debug, Clone)]
pub struct JiraPanelState {
    pub query: String,
    pub issues: Vec<JiraIssueSummary>,
    pub selected: usize,
    pub loading: bool,
    pub error: Option<String>,
    pub view: JiraView,
}

impl JiraPanelState {
    pub fn new(issues: Vec<JiraIssueSummary>, loading: bool) -> Self {
        Self {
            query: String::new(),
            issues: issues.iter().map(JiraIssueSummary::sanitized).collect(),
            selected: 0,
            loading,
            error: None,
            view: JiraView::List,
        }
    }

    pub fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.selected = 0;
    }

    pub fn pop_char(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    /// Fuzzy-filters issues by `key` and `summary`, preserving deterministic order.
    pub fn filtered(&self) -> Vec<(usize, &JiraIssueSummary)> {
        let mut scored: Vec<(i64, usize, &JiraIssueSummary)> = self
            .issues
            .iter()
            .enumerate()
            .filter_map(|(idx, issue)| {
                let key_score = fuzzy_match(&self.query, &issue.key);
                let summary_score = fuzzy_match(&self.query, &issue.summary);
                let best = match (key_score, summary_score) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }?;
                Some((best, idx, issue))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored
            .into_iter()
            .map(|(_, idx, item)| (idx, item))
            .collect()
    }

    pub fn move_up(&mut self) {
        let count = self.filtered().len();
        if count > 0 {
            self.selected = if self.selected == 0 {
                count - 1
            } else {
                self.selected - 1
            };
        }
    }

    pub fn move_down(&mut self) {
        let count = self.filtered().len();
        if count > 0 {
            self.selected = (self.selected + 1) % count;
        }
    }

    pub fn selected_issue(&self) -> Option<&JiraIssueSummary> {
        let filtered = self.filtered();
        filtered.get(self.selected).map(|(_, item)| *item)
    }

    pub fn clamp_selection(&mut self) {
        let count = self.filtered().len();
        if count == 0 {
            self.selected = 0;
        } else if self.selected >= count {
            self.selected = count - 1;
        }
    }
}

/// Validates a Jira ticket key against `^[A-Z][A-Z0-9]+-[0-9]+$` (§4.3, §11.3).
pub fn is_valid_ticket_key(raw: &str) -> bool {
    let mut parts = raw.split('-');
    let Some(project) = parts.next() else {
        return false;
    };
    let Some(number) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }

    let proj_bytes = project.as_bytes();
    if proj_bytes.len() < 2 || !proj_bytes[0].is_ascii_uppercase() {
        return false;
    }
    if !proj_bytes[1..]
        .iter()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return false;
    }

    let num_bytes = number.as_bytes();
    !num_bytes.is_empty() && num_bytes.iter().all(u8::is_ascii_digit)
}

/// Removes ANSI escape sequences and control characters for single-line display (E12).
pub fn sanitize_inline(raw: &str) -> String {
    let stripped = strip_ansi(raw);
    let mut out = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        if c == '\n' || c == '\r' || c == '\t' {
            out.push(' ');
        } else if !c.is_control() {
            out.push(c);
        }
    }
    out
}

/// Removes ANSI escape sequences and non-newline/tab control characters for multiline display (E12).
pub fn sanitize_multiline(raw: &str) -> String {
    let stripped = strip_ansi(raw);
    stripped
        .chars()
        .filter(|&c| c == '\n' || c == '\t' || (!c.is_control() && c != '\r'))
        .collect()
}
