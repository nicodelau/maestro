pub mod adf;
pub mod client;
pub mod config;
pub mod login;
pub mod models;
pub mod request;
pub mod transport;

pub use adf::{adf_to_markdown, extract_acceptance_section};
pub use client::{filter_acceptance_fields, JiraClient, SEARCH_MAX_RESULTS};
pub use config::{
    ensure_work_profile, issue_project_key, validate_cloud_id, validate_email, validate_field_id,
    validate_issue_key, validate_project_key, validate_site, AuthKind, JiraAuth, JiraConfig,
    DEFAULT_PROJECTS, JIRA_CONFIG_FILE, JIRA_TOKEN_FILE,
};
pub use login::{login, login_with, resolve_cloud_id, LoginOptions, LoginResult};
pub use models::{JiraField, JiraIssue, JiraIssueSummary};
pub use request::{
    build_ticket_request, escape_ticket_text, sanitize_for_display, sanitize_inline,
    TICKET_BLOCK_MAX_BYTES,
};
pub use transport::{
    validate_request_url, AllowedTarget, HttpResponse, HttpTransport, MockTransport,
    RecordedRequest, UreqTransport, JIRA_TIMEOUT_SECS, MAX_RESPONSE_BYTES,
};
