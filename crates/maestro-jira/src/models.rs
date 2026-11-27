use serde::{Deserialize, Serialize};

/// Compact Jira issue metadata returned by search queries (spec 0004 §11.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraIssueSummary {
    pub key: String,
    pub kind: String,
    pub status: String,
    pub priority: String,
    pub summary: String,
    pub updated: String,
}

/// Full Jira issue content rendered to Markdown for display or request building (spec 0004 §11.6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraIssue {
    pub key: String,
    pub summary: String,
    pub description_md: String,
    pub acceptance_md: Option<String>,
}

/// Jira field metadata returned by `GET /rest/api/3/field` (spec 0004 D19).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JiraField {
    pub id: String,
    pub name: String,
}
