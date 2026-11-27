use std::collections::VecDeque;
use std::io::Read as _;
use std::sync::Mutex;
use std::time::Duration;

use maestro_core::{ErrorCode, MaestroError, Result};

use crate::config::{validate_site, JiraConfig};

/// Hard timeout for Jira HTTP requests (spec 0004 §4.1).
pub const JIRA_TIMEOUT_SECS: u64 = 15;

/// Upper bound on a single Jira HTTP response body (4 MiB).
pub const MAX_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;

/// Host and path prefix allowlist for a Jira HTTP transport (spec 0004 §10 E4/E14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowedTarget {
    pub host: String,
    pub path_prefix: String,
}

/// Minimal HTTP response returned by [`HttpTransport::get`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Read-only HTTP transport for Jira (GET only; spec 0004 D18 & criterion 34).
pub trait HttpTransport: Send + Sync {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpResponse>;
}

/// Validates that `url` uses `https://`, targets the exact allowed host (no userinfo/port),
/// contains no path traversal segments, and matches `allowed.path_prefix`.
pub fn validate_request_url(url: &str, allowed: &AllowedTarget) -> Result<()> {
    if url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira request URL contains control characters",
        ));
    }

    let Some(without_scheme) = url.strip_prefix("https://") else {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira requests must use https://",
        ));
    };

    let Some((authority, rest)) = without_scheme.split_once('/') else {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira request URL is missing a path",
        ));
    };

    if authority.is_empty()
        || authority.contains('@')
        || authority.contains(':')
        || authority.contains('?')
        || authority.contains('#')
        || authority.chars().any(char::is_whitespace)
    {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira request URL has an invalid host authority",
        ));
    }

    if authority != allowed.host {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "Jira request host '{authority}' is not allowed (expected '{}')",
                allowed.host
            ),
        ));
    }

    if rest.contains('#') {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira request URL must not contain fragments",
        ));
    }

    let path_without_slash = rest.split_once('?').map_or(rest, |(path, _)| path);
    let path_lower = path_without_slash.to_ascii_lowercase();
    if path_without_slash.contains('\\')
        || path_lower.contains("%2e")
        || path_lower.contains("%2f")
        || path_lower.contains("%5c")
    {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            "Jira request URL contains disallowed path encoding",
        ));
    }

    for segment in path_without_slash.split('/') {
        if segment == "." || segment == ".." {
            return Err(MaestroError::new(
                ErrorCode::PolicyDenied,
                "Jira request URL contains path traversal segment",
            ));
        }
    }

    let full_path = format!("/{path_without_slash}");
    if !full_path.starts_with(&allowed.path_prefix) {
        return Err(MaestroError::new(
            ErrorCode::PolicyDenied,
            format!(
                "Jira request path '{full_path}' is outside allowed prefix '{}'",
                allowed.path_prefix
            ),
        ));
    }

    Ok(())
}

/// Real HTTPS-only transport backed by `ureq` with `redirects(0)` and a 15 s timeout.
#[derive(Debug, Clone)]
pub struct UreqTransport {
    agent: ureq::Agent,
    allowed: AllowedTarget,
}

impl UreqTransport {
    pub fn new(allowed: AllowedTarget) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(JIRA_TIMEOUT_SECS))
            .redirects(0)
            .build();
        Self { agent, allowed }
    }

    pub fn for_config(cfg: &JiraConfig) -> Self {
        Self::new(cfg.allowed_target())
    }

    pub fn for_site(site: &str) -> Result<Self> {
        let valid = validate_site(site)?;
        Ok(Self::new(AllowedTarget {
            host: valid,
            path_prefix: "/".to_string(),
        }))
    }
}

impl HttpTransport for UreqTransport {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpResponse> {
        validate_request_url(url, &self.allowed)?;

        let mut req = self.agent.get(url);
        for (key, value) in headers {
            req = req.set(key, value);
        }

        match req.call() {
            Ok(resp) => {
                let status = resp.status();
                if (300..400).contains(&status) {
                    return Err(MaestroError::new(
                        ErrorCode::Network,
                        format!("Jira HTTP redirect ({status}) rejected"),
                    ));
                }
                let body = read_bounded_body(resp)?;
                Ok(HttpResponse { status, body })
            }
            Err(ureq::Error::Status(code, resp)) => {
                let body = read_bounded_body(resp).unwrap_or_default();
                Ok(HttpResponse { status: code, body })
            }
            Err(ureq::Error::Transport(err)) => Err(MaestroError::new(
                ErrorCode::Network,
                format!("Jira HTTP transport error: {:?}", err.kind()),
            )),
        }
    }
}

fn read_bounded_body(resp: ureq::Response) -> Result<String> {
    let mut buf = Vec::new();
    let mut reader = resp.into_reader().take(MAX_RESPONSE_BYTES + 1);
    reader.read_to_end(&mut buf).map_err(|err| {
        MaestroError::new(
            ErrorCode::Network,
            format!("failed to read Jira HTTP response body: {err}"),
        )
    })?;
    if buf.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("Jira HTTP response exceeded maximum size ({MAX_RESPONSE_BYTES} bytes)"),
        ));
    }
    String::from_utf8(buf).map_err(|err| {
        MaestroError::new(
            ErrorCode::OutputInvalid,
            format!("Jira HTTP response was not valid UTF-8: {err}"),
        )
    })
}

/// Recorded GET request captured by [`MockTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
}

/// Deterministic in-memory mock transport for unit and integration tests.
#[derive(Debug, Default)]
pub struct MockTransport {
    requests: Mutex<Vec<RecordedRequest>>,
    responses: Mutex<VecDeque<Result<HttpResponse>>>,
}

impl MockTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_responses(responses: Vec<Result<HttpResponse>>) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::from(responses)),
        }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }
}

impl HttpTransport for MockTransport {
    fn get(&self, url: &str, headers: &[(String, String)]) -> Result<HttpResponse> {
        let mut reqs = self
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reqs.push(RecordedRequest {
            url: url.to_string(),
            headers: headers.to_vec(),
        });
        drop(reqs);

        let mut resps = self
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        resps.pop_front().unwrap_or_else(|| {
            Ok(HttpResponse {
                status: 200,
                body: "{}".to_string(),
            })
        })
    }
}
